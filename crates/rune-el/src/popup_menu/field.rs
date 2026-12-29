use super::PopupMenu;
use crate::PointerPress;

/// Context handed to [`El::field_menu`](crate::El::field_menu) when Rune builds or resolves a
/// text field's built-in context menu.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldMenuContext {
    point: PointerPress,
    hit_offset: Option<usize>,
    caret: usize,
    selection: (usize, usize),
    misspelled_word: Option<(usize, usize)>,
}

impl FieldMenuContext {
    #[doc(hidden)] pub fn new(
        point: PointerPress,
        hit_offset: Option<usize>,
        caret: usize,
        selection: (usize, usize),
        misspelled_word: Option<(usize, usize)>,
    ) -> Self {
        Self { point, hit_offset, caret, selection, misspelled_word }
    }

    /// Where the menu was opened, in window points (the secondary-press point, or the focused
    /// field's bottom-left for keyboard Menu / Shift+F10).
    pub fn point(&self) -> PointerPress { self.point }

    /// UTF-8 byte offset in [`TextEdit::text`](crate::TextEdit::text) under the secondary press,
    /// or `None` when opened from the keyboard or touch selection toolbar.
    pub fn hit_offset(&self) -> Option<usize> { self.hit_offset }

    /// Current caret byte offset (`edit.focus`) after Rune's right-click caret/word placement.
    pub fn caret(&self) -> usize { self.caret }

    /// Current ordered selection byte range (`edit.range()`) when the menu opens.
    pub fn selection(&self) -> (usize, usize) { self.selection }

    /// Byte range of the misspelled word at the click, caret, or selection, when Rune's spell
    /// checker detected one.
    pub fn misspelled_word(&self) -> Option<(usize, usize)> { self.misspelled_word }
}

/// A text field's context-menu request handed to [`App::on_field_menu`](crate::App::on_field_menu)
/// on platforms where [`popup_menu_supported`](super::popup_menu_supported) is false (such as Linux), or on macOS and Windows
/// when [`App::in_window_popup_menus`](crate::App::in_window_popup_menus) is enabled.
///
/// Inspect [`Self::menu`] with [`PopupMenu::entries`] to build an in-window menu at
/// [`Self::point`], then answer with [`Tx::resolve_field_menu`](crate::Tx::resolve_field_menu).
///
/// ```
/// use rune::{App, AppSpec, FieldMenuRequest, PopupEntry, Tx, el};
///
/// struct S { open_menu: Option<FieldMenuRequest> }
/// let _app = App::new(AppSpec::new("demo", (480.0, 320.0), || S { open_menu: None }, |_, _| el()))
///     .on_field_menu(|s: &mut S, req: FieldMenuRequest, _tx: &mut Tx| {
///         let _entries: &[PopupEntry] = req.menu().entries();
///         s.open_menu = Some(req);
///     });
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct FieldMenuRequest {
    field_key: Option<String>,
    field_path: String,
    point: PointerPress,
    menu: PopupMenu,
}

impl FieldMenuRequest {
    #[doc(hidden)] pub fn new(field_key: Option<String>, field_path: String, point: PointerPress, menu: PopupMenu) -> Self {
        Self { field_key, field_path, point, menu }
    }

    /// The text field's element key (`El::key`), if one was set.
    pub fn field_key(&self) -> Option<&str> { self.field_key.as_deref() }

    /// The text field's full tree path.
    pub fn field_path(&self) -> &str { &self.field_path }

    /// Where the menu was requested, in view points (the secondary-press point, or the focused
    /// field's bottom-left for keyboard Menu / Shift+F10).
    pub fn point(&self) -> PointerPress { self.point }

    /// The ready-built field menu (spelling suggestions, Cut, Copy, Paste, Select All,
    /// Spellcheck, Spellcheck Languages). Read its items with [`PopupMenu::entries`].
    pub fn menu(&self) -> &PopupMenu { &self.menu }

    /// Consumes the request and returns its [`PopupMenu`].
    pub fn into_menu(self) -> PopupMenu { self.menu }
}
