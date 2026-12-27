//! Images (`![alt](src)`), as `markdown.css` draws them: at their own size up to the text's
//! width, rounded 4, 24 above and below; until the app has the picture (or when it never will),
//! Chromium's broken-image glyph and the alt text.

use rune::{Image, Pixels};

use super::*;

#[cfg(test)]
#[path = "image_tests.rs"]
mod tests;

/// The picture an app has for an image's source.
pub(super) type ImageWire = Rc<dyn Fn(&str) -> Option<Image>>;
type ImageFrameFn = Rc<dyn Fn(El, &ImageFrame<'_>) -> El>;
type ImageFallbackFn = Rc<dyn Fn(&str, &str) -> Option<El>>;

/// Callbacks wrapping a shown image or replacing an unready one
/// (see [`Markdown::image_frame`] and [`Markdown::image_fallback`]).
#[derive(Clone, Default)]
pub(super) struct ImagePress {
    pub(super) frame: Option<ImageFrameFn>,
    pub(super) fallback: Option<ImageFallbackFn>,
}

/// How [`Markdown`] draws an image (`![alt](src)`) when no ready picture is available
/// (no [`Markdown::images`] callback, `None`, still decoding, or failed to decode).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MissingImage {
    /// Chromium's 16 pt broken-image glyph followed by the alt text (the default; nothing when
    /// alt text is empty).
    #[default]
    Glyph,
    /// The alt text alone with no broken-image glyph and no zoom-in cursor, keeping
    /// `role("image")`, its accessible label, and the image block's margins (nothing when alt
    /// text is empty).
    AltText,
    /// Nothing drawn (`h(0.0)`), even when the image has alt text.
    Hidden,
}

/// An image [`Markdown::image_frame`] is wrapping.
#[non_exhaustive]
pub struct ImageFrame<'a> {
    /// Its source as written.
    pub src: &'a str,
    /// Its alt text.
    pub alt: &'a str,
    /// The picture it shows.
    pub image: &'a Image,
}

/// Chromium's 16 point broken-image glyph, as straight-alpha RGBA.
const BROKEN: &[u8; 1024] = include_bytes!("broken-image.rgba");

rune_core::tls::thread_local! {
    // Immutable 16x16 broken-image placeholder `Pixels` shared across runtimes on this thread.
    static BROKEN_PIXELS: Pixels = {
        let p = Pixels::new();
        p.set(16, 16, BROKEN.to_vec());
        p
    };
}

impl Markdown {
    /// The picture for an image's source as written (`![alt](src)`): a decoded or decoding
    /// [`Image`] from the app's cache, or `None` when it has none. Until it decodes, and without
    /// one, the image shows Chromium's broken-image glyph and its alt text, as a web page does
    /// for an `<img>` with no picture. Without this, every image does.
    pub fn images(mut self, f: impl Fn(&str) -> Option<Image> + 'static) -> Self {
        self.images = Some(Rc::new(f));
        self
    }

    /// Draws `f(image, frame)` in place of each image that shows its picture, so an app can
    /// open it larger on a press (`markdown.css`'s `cursor: zoom-in`, a button named by its alt
    /// text), key it for a flight into a viewer, or attach an opt-in
    /// [`ImageMenu`](rune::ImageMenu) (`el.image_menu(ImageMenu::new(frame.image)...)`).
    ///
    /// When `f` sets `.key(...)` on the returned element, Markdown keeps that key on the framed
    /// image inside the outer block container (`b{index}` or [`Markdown::block_keys`]). Leaving
    /// the returned element unkeyed places the block key directly on it with no extra wrapper.
    ///
    /// ```
    /// # use rune::ImageMenu;
    /// # use rune_kit_core::{Kit, Markdown};
    /// # let kit = Kit::neutral(true);
    /// let _doc = Markdown::new("![Diagram](https://example.com/diagram.svg)")
    ///     .image_frame(|el, frame| {
    ///         el.image_menu(ImageMenu::new(frame.image).address(frame.src))
    ///     })
    ///     .build(&kit);
    /// ```
    pub fn image_frame(mut self, f: impl Fn(El, &ImageFrame<'_>) -> El + 'static) -> Self {
        self.on_image.get_or_insert_with(Default::default).frame = Some(Rc::new(f));
        self
    }

    /// Draws a placeholder for each image (`![alt](src)`) whose picture is not ready yet
    /// (no [`Markdown::images`] callback, `None`, still decoding, or failed to decode).
    ///
    /// Returning `Some(el)` draws `el` inside the image's block container and key so an app can
    /// reserve space while a picture loads or distinguish loading from failed images. Returning
    /// `None` falls back to [`Markdown::missing_image`].
    pub fn image_fallback(mut self, f: impl Fn(&str, &str) -> Option<El> + 'static) -> Self {
        self.on_image.get_or_insert_with(Default::default).fallback = Some(Rc::new(f));
        self
    }

    /// How an image without a ready picture is drawn ([`MissingImage::Glyph`] by default).
    ///
    /// Pass [`MissingImage::AltText`] when the app deliberately skips loading images and wants
    /// only the alt text without a broken-image glyph or zoom-in cursor, or
    /// [`MissingImage::Hidden`] to omit missing images altogether.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, Markdown, MissingImage};
    /// # let kit = Kit::neutral(true);
    /// let _doc = Markdown::new("![Screenshot](docs/screenshot.png)")
    ///     .missing_image(MissingImage::AltText)
    ///     .build(&kit);
    /// ```
    pub fn missing_image(mut self, mode: MissingImage) -> Self {
        self.missing_image = mode;
        self
    }
}

impl Renderer<'_> {
    pub(super) fn image(&self, src: &str, alt: &str, title: &str) -> El {
        let shown = self.images.as_ref().and_then(|f| f(src)).filter(|i| i.is_ready() && i.error().is_none()).and_then(|i| Some((i.size()?, i)));
        let Some(([w, _], picture)) = shown else {
            return self
                .on_image
                .as_ref()
                .and_then(|cb| cb.fallback.as_ref())
                .and_then(|f| f(src, alt))
                .unwrap_or_else(|| self.broken(alt));
        };
        // Its own size in points, as a browser draws an image's pixels at 1x, up to the text's width.
        let mut e = el().role("image").label(if alt.is_empty() { "Image preview" } else { alt }).w_full().max_w(w as f32).pixels(picture.pixels()).radius(4.0).cursor(Cursor::ZoomIn);
        if !title.is_empty() {
            e = e.help(title);
        }
        match self.on_image.as_ref().and_then(|cb| cb.frame.as_ref()) {
            Some(frame) => frame(e, &ImageFrame { src, alt, image: &picture }),
            None => e,
        }
    }

    /// An image without its picture: Chromium's broken-image glyph and alt text by default
    /// ([`MissingImage::Glyph`]), the alt text alone without glyph or zoom cursor
    /// ([`MissingImage::AltText`]), or nothing ([`MissingImage::Hidden`], or empty alt text).
    fn broken(&self, alt: &str) -> El {
        if self.missing_image == MissingImage::Hidden || alt.is_empty() {
            return el().w_full().h(0.0);
        }
        let ink = self.flow.get().ink.unwrap_or(self.s.text);
        let mut alt_el = self.with_reveal(text(alt.to_owned()).font(self.s.body).color(ink));
        if self.wrap_anywhere {
            alt_el = alt_el.wrap_anywhere();
        }
        match self.missing_image {
            MissingImage::Glyph => {
                let glyph = BROKEN_PIXELS.with(|p| el().size(16.0, 16.0).pixels(p).a11y_hidden());
                row().role("image").label(alt).w_full().gap(6.0).cursor(Cursor::ZoomIn).child(glyph).child(alt_el.shrink())
            }
            MissingImage::AltText => {
                let alt_el = if self.selectable { alt_el.selectable(true).selection_color(self.s.selection) } else { alt_el };
                row().role("image").label(alt).w_full().child(alt_el.shrink())
            }
            MissingImage::Hidden => unreachable!(),
        }
    }
}
