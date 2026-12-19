//! Cross-platform payload, predicate, and [`El::on_adaptive_glyph`] setter for inline adaptive
//! image glyphs (such as Genmoji on iOS 18.0+).

use std::rc::Rc;

use crate::el::{El, Tx};
use crate::states::downcast;

use super::InputSpec;

/// An inline adaptive image glyph (such as a Genmoji on iOS 18.0+) delivered to
/// [`El::on_adaptive_glyph`].
///
/// Keeps `rune-edit` free of binary image storage: store [`Self::image_bytes`] in app state,
/// insert a [`Mark::Pill`](crate::Mark::Pill) with
/// [`TextEdit::insert_pill`](crate::TextEdit::insert_pill), and render it inline with
/// [`El::pill_inline_image`].
#[derive(Clone, PartialEq, Eq)]
pub struct AdaptiveGlyph {
    /// Stable platform identifier for this glyph (`NSAdaptiveImageGlyph.contentIdentifier`).
    pub content_identifier: String,
    /// Accessible textual description of the glyph (`NSAdaptiveImageGlyph.contentDescription`).
    pub content_description: String,
    /// Raw multi-resolution image payload (`NSAdaptiveImageGlyph.imageContent`, bounded to
    /// [`Self::MAX_IMAGE_BYTES`]).
    pub image_bytes: Vec<u8>,
    /// Full-field UTF-8 byte range to replace when the platform supplied a valid replacement
    /// range, or `None` when inserting at the current caret/selection (for example when the
    /// platform passed no range or `NSNotFound`).
    pub replacement_range: Option<std::ops::Range<usize>>,
}

impl AdaptiveGlyph {
    /// Maximum raw `image_bytes` payload length (`16 MiB`) accepted from the platform.
    pub const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
}

impl std::fmt::Debug for AdaptiveGlyph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdaptiveGlyph")
            .field("content_identifier", &self.content_identifier)
            .field("content_description", &self.content_description)
            .field("image_bytes_len", &self.image_bytes.len())
            .field("replacement_range", &self.replacement_range)
            .finish()
    }
}

impl InputSpec {
    /// Whether this field accepts inline adaptive image glyphs (registers
    /// [`El::on_adaptive_glyph`] and is not secure directly or via inherited ancestry).
    #[inline]
    #[doc(hidden)]
    pub fn accepts_adaptive_glyph(&self) -> bool {
        !self.secure && !self.edit.is_secure() && self.adaptive_glyph.is_some()
    }
}

impl El {
    /// Handle an inline adaptive image glyph (such as a Genmoji on iOS 18.0+) inserted into this
    /// [`text_input`](crate::text_input).
    ///
    /// On iOS, `RuneTextInput` advertises `supportsAdaptiveImageGlyph` as `YES` only while a
    /// focused editable field sets this callback and is not [`El::secure`] (directly, on its
    /// [`TextEdit`](crate::TextEdit), or inside a secure subtree). No-op on non-input or secure
    /// elements.
    ///
    /// Because `rune-edit` stays binary-free, store [`AdaptiveGlyph::image_bytes`] in app state,
    /// insert a pill via [`TextEdit::insert_pill`](crate::TextEdit::insert_pill), and render it
    /// inline with [`El::pill_inline_image`]. Ignored on platforms without adaptive image glyphs.
    ///
    /// ```no_run
    /// # use rune::{AdaptiveGlyph, TextEdit, TextStyle, text_input};
    /// # struct App { draft: TextEdit, glyphs: Vec<AdaptiveGlyph> }
    /// # let s = App { draft: TextEdit::new("").rich(), glyphs: Vec::new() };
    /// let _ = text_input(&s.draft, TextStyle::new(14.0, 400.0))
    ///     .on_edit(|s: &mut App| &mut s.draft)
    ///     .on_adaptive_glyph(|s: &mut App, glyph, _| {
    ///         let (id, alt) = (glyph.content_identifier.clone(), glyph.content_description.clone());
    ///         s.glyphs.push(glyph);
    ///         s.draft.insert_pill(id, &alt);
    ///     });
    /// ```
    pub fn on_adaptive_glyph<S: 'static>(
        mut self,
        f: impl Fn(&mut S, AdaptiveGlyph, &mut Tx) + 'static,
    ) -> Self {
        rune_core::render_used::mark_layer_isolation();
        if let Some(cold) = self.cold.get_mut_if_some() {
            let a11y_secure = cold.a11y.secure;
            if let Some(input) = cold.input.as_deref_mut() {
                input.adaptive_glyph = if a11y_secure || input.secure || input.edit.is_secure() {
                    None
                } else {
                    Some(Rc::new(move |s, glyph, tx| f(downcast::<S>(s), glyph, tx)))
                };
            }
        }
        self
    }
}
