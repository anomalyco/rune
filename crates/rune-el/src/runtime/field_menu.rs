/// What a field menu's items act on once one is picked.
#[doc(hidden)] pub struct FieldMenu {
    #[doc(hidden)] pub path: Box<str>,
    /// The misspelled word the menu offers suggestions for: its byte range and text.
    #[doc(hidden)] pub word: Option<(usize, usize, Box<str>)>,
    #[doc(hidden)] pub suggestions: Box<[Box<str>]>,
    #[doc(hidden)] pub toggle: Option<(bool, crate::el::WindowFocusFn)>,
    /// The dictionaries checking text when the menu opened, and what keeps a new choice.
    #[doc(hidden)] pub languages: Option<(Box<[Box<str>]>, crate::el::LanguagesFn)>,
    /// App customization hook (`El::field_menu`) for non-built-in item picks.
    #[doc(hidden)] pub custom_pick: Option<(crate::el::FieldMenuPickFn, crate::FieldMenuContext)>,
    /// Selected plain text snapshotted for eligible fields (non-secure and without
    /// `El::on_input_copy`) when the menu opened, used if the field unmounts before picking Copy.
    #[doc(hidden)] pub copy_text: Option<String>,
}

impl FieldMenu {
    #[doc(hidden)] pub fn path(&self) -> &str { &self.path }

    #[doc(hidden)] pub fn test_suggestion(path: &str, word: (usize, usize, &str), suggestion: &str) -> Self {
        Self {
            path: path.into(),
            word: Some((word.0, word.1, word.2.into())),
            suggestions: vec![suggestion.into()].into_boxed_slice(),
            toggle: None,
            languages: None,
            custom_pick: None,
            copy_text: None,
        }
    }
}
