use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

/// Original image source handed to `Save Image As…` so SVG, SVGZ, APNG, animated GIF and
/// animated WebP are saved verbatim off the UI thread rather than re-encoded.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SaveSource {
    Bytes(Arc<[u8]>),
    Path(PathBuf),
}

/// Configuration for an opt-in image context menu ([`El::image_menu`](crate::El::image_menu)):
/// **Save Image As…**, **Copy Image**, and **Copy Image Address** in Chromium's order.
///
/// Composes directly with `rune_kit::Markdown::image_frame(|el, frame| el.image_menu(...))`.
///
/// ```
/// # use std::sync::Arc;
/// # use rune::{Image, ImageMenu, SurfaceFit, el};
/// # fn _view(img: &Image, raw_bytes: &Arc<[u8]>) {
/// let _photo = el()
///     .size(320.0, 200.0)
///     .pixels_fit(img.pixels(), SurfaceFit::Fit)
///     .image_menu(
///         ImageMenu::new(img)
///             .save_bytes(raw_bytes.clone())
///             .file_name("diagram.svg")
///             .address("https://example.com/diagram.svg"),
///     );
/// # }
/// ```
#[derive(Clone)]
pub struct ImageMenu {
    #[doc(hidden)] pub image: crate::Image,
    #[doc(hidden)] pub save: Option<SaveSource>,
    #[doc(hidden)] pub file_name: Option<String>,
    #[doc(hidden)] pub address: Option<String>,
}

impl std::fmt::Debug for ImageMenu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("ImageMenu");
        s.field("image", &self.image);
        match &self.save {
            Some(SaveSource::Bytes(b)) => { s.field("save_bytes", &b.len()); }
            Some(SaveSource::Path(p)) => { s.field("save_path", p); }
            None => { s.field("save", &None::<()>); }
        }
        s.field("file_name", &self.file_name)
            .field("address", &self.address)
            .finish()
    }
}

impl PartialEq for ImageMenu {
    fn eq(&self, other: &Self) -> bool {
        self.image.id() == other.image.id()
            && self.file_name == other.file_name
            && self.address == other.address
            && match (&self.save, &other.save) {
                (None, None) => true,
                (Some(SaveSource::Bytes(a)), Some(SaveSource::Bytes(b))) => Arc::ptr_eq(a, b),
                (Some(SaveSource::Path(a)), Some(SaveSource::Path(b))) => a == b,
                _ => false,
            }
    }
}

impl ImageMenu {
    /// Start an image context menu for `image`. By itself this offers **Copy Image** (enabled
    /// once `image` has decoded with no error and within 64 megapixels). Add
    /// [`Self::save_bytes`] or [`Self::save_path`] to offer **Save Image As…** on native targets,
    /// and [`Self::address`] to offer **Copy Image Address**.
    pub fn new(image: &crate::Image) -> Self {
        crate::el::used::mark_selection();
        Self {
            image: image.clone(),
            save: None,
            file_name: None,
            address: None,
        }
    }

    /// Original encoded bytes written verbatim on a background thread when the user picks
    /// **Save Image As…** (preserving SVG, SVGZ, APNG, animated GIF and animated WebP). Clears
    /// any earlier [`Self::save_path`]. On `wasm32`, **Save Image As…** is omitted because
    /// [`Tx::save_file`](crate::Tx::save_file) is not yet supported on the web.
    pub fn save_bytes(mut self, bytes: impl Into<Arc<[u8]>>) -> Self {
        self.save = Some(SaveSource::Bytes(bytes.into()));
        self
    }

    /// Original regular file copied verbatim on a background thread when the user picks
    /// **Save Image As…** (refusing non-regular files and files over 256 MiB). Clears any
    /// earlier [`Self::save_bytes`]. On `wasm32`, **Save Image As…** is omitted because
    /// [`Tx::save_file`](crate::Tx::save_file) is not yet supported on the web.
    pub fn save_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.save = Some(SaveSource::Path(path.into()));
        self
    }

    /// Suggested filename for the **Save Image As…** dialog (path separators, control
    /// characters and `..` are stripped). An empty string clears it.
    pub fn file_name(mut self, name: impl Into<String>) -> Self {
        let name = name.into();
        self.file_name = (!name.is_empty()).then_some(name);
        self
    }

    /// Source URL offered by **Copy Image Address** (shown only when valid under
    /// `http:` or `https:`) and used to infer a
    /// filename when [`Self::file_name`] and [`Self::save_path`] are unset. An empty string
    /// clears it.
    pub fn address(mut self, url: impl Into<String>) -> Self {
        let url = url.into();
        self.address = (!url.is_empty()).then_some(url);
        self
    }

    /// Validated address eligible for **Copy Image Address** (`http:` or `https:`).
    #[doc(hidden)] pub fn valid_address(&self) -> Option<&str> {
        let raw = self.address.as_deref()?;
        let checked = crate::open_url::check(raw).ok()?;
        (checked.starts_with("http://") || checked.starts_with("https://")).then(|| raw.trim())
    }

    /// Pure menu state derived in O(1) from `self` without touching the filesystem or encoding.
    #[doc(hidden)] pub fn target(&self, can_save: bool) -> ImageMenuTarget {
        let ready = self.image.is_ready() && self.image.error().is_none();
        let within_pixels = self.image.size().is_some_and(|[w, h]| crate::clipboard::valid_image_size(w, h));
        ImageMenuTarget {
            has_save: can_save && self.save.is_some(),
            ready,
            copy_enabled: ready && within_pixels,
            has_address: self.valid_address().is_some(),
        }
    }
}

impl crate::El {
    /// Attach an opt-in image context menu (**Save Image As…**, **Copy Image**, **Copy Image
    /// Address**) to this element.
    ///
    /// Stored cold behind an `Rc` so elements without it pay zero bytes. An explicit
    /// [`El::on_secondary_press`] on this element always wins; otherwise this menu wins over an
    /// ancestor's `on_secondary_press`. Does not make the element implicitly focusable; if the
    /// element is focusable or active descendant, Menu / Shift+F10 and AccessKit
    /// `ShowContextMenu` open it too.
    ///
    /// Composes straight onto `rune_kit::Markdown::image_frame(|el, frame| el.image_menu(...))`.
    ///
    /// ```
    /// # use rune::{Image, ImageMenu, SurfaceFit, el};
    /// # fn _photo(img: &Image) {
    /// let _el = el()
    ///     .size(200.0, 120.0)
    ///     .pixels_fit(img.pixels(), SurfaceFit::Fit)
    ///     .image_menu(ImageMenu::new(img).address("https://example.com/photo.png"));
    /// # }
    /// ```
    pub fn image_menu(mut self, menu: ImageMenu) -> Self {
        crate::el::used::mark_selection();
        self.vis.cold.image_menu = Some(Rc::new(menu));
        self
    }
}


#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageMenuTarget {
    pub has_save: bool,
    pub ready: bool,
    pub copy_enabled: bool,
    pub has_address: bool,
}
