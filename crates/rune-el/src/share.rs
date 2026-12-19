use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use crate::Tx;
use crate::popup_menu::PopupAnchor;

/// What to share: any of a text, a link and files.
///
/// ```
/// # use rune::Share;
/// let share = Share::new().text("Notes from today").url("https://example.com/notes/42");
/// assert!(!share.is_empty());
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    #[doc(hidden)] pub title: Option<String>,
    pub text: Option<String>,
    #[doc(hidden)] pub url: Option<String>,
    pub files: Vec<PathBuf>,
}

impl Share {
    /// Creates an empty share payload.
    pub fn new() -> Self {
        Self::default()
    }

    /// A title for what is shared, where the sheet shows one (the web's, and a mail's subject on
    /// some platforms).
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Plain text to share.
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }

    /// A URL string to share.
    pub fn url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    /// A file to share by its path. The web shares no files: a share with one is refused there.
    pub fn file(mut self, path: impl Into<PathBuf>) -> Self {
        self.files.push(path.into());
        self
    }

    /// Returns `true` when no non-empty text, non-empty URL or file path is attached.
    pub fn is_empty(&self) -> bool {
        self.text.as_deref().is_none_or(str::is_empty)
            && self.url.as_deref().is_none_or(str::is_empty)
            && self.files.is_empty()
    }

    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn to_json(&self) -> rune_json::Value {
        let files: Vec<_> = self.files.iter().map(|f| f.display().to_string()).collect();
        rune_json::json!({ "title": self.title.as_deref(), "text": self.text.as_deref(), "url": self.url.as_deref(), "files": files })
    }
}

/// Why nothing was shared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareError {
    /// The share holds no text, link or file.
    Empty,
    /// A share sheet is already up.
    Busy,
    /// This platform, or this host, has no share sheet.
    Unsupported(String),
    /// The system's sheet couldn't share it.
    Failed(String),
}

impl std::fmt::Display for ShareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("nothing to share"),
            Self::Busy => f.write_str("a share sheet is already open"),
            Self::Unsupported(why) => write!(f, "sharing is unsupported: {why}"),
            Self::Failed(why) => write!(f, "couldn't share: {why}"),
        }
    }
}

impl std::error::Error for ShareError {}

/// What [`Tx::share`]'s callback gets: where it was shared (the system's name for the activity or
/// service the user chose), `Ok(None)` when the user closed the sheet, or why nothing was shared.
///
/// On Android, selecting a target returns `Ok(Some(component))` (the chosen `ComponentName`'s
/// flattened short string via `Intent.createChooser` and `Intent.EXTRA_CHOSEN_COMPONENT`).
/// Dismissing the sheet, picking an in-sheet action such as Copy, or sharing from an embedded
/// `RuneView` without `onShare` wired returns `Ok(None)`.
pub type ShareResult = Result<Option<String>, ShareError>;

#[doc(hidden)] pub type DoneFn = Box<dyn FnOnce(crate::states::States<'_>, ShareResult, &mut Tx)>;

#[doc(hidden)] pub struct Request {
    #[doc(hidden)] pub share: Share,
    #[doc(hidden)] pub anchor: PopupAnchor,
    #[doc(hidden)] pub on_done: DoneFn,
}

/// A `Tx`'s share. `Tx` is `Clone`; clones share the request and the runtime takes it once.
#[derive(Clone)]
#[doc(hidden)] pub struct Call(Rc<RefCell<Option<Request>>>);

impl Call {
    #[doc(hidden)] pub fn take(&self) -> Option<Request> {
        self.0.borrow_mut().take()
    }
}

impl std::fmt::Debug for Call {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ShareCall")
            .field(&self.0.borrow().as_ref().map(|r| &r.share))
            .finish()
    }
}

impl Tx {
    /// Shows the system's share sheet for `share` once this handler's frame is done, beside
    /// `anchor` (an element's key, or a point) where the sheet points at something: an iPad's
    /// popover, a Mac's picker. On Android, it opens `Intent.createChooser`, reporting
    /// `Ok(Some(component))` when a target is chosen or `Ok(None)` when dismissed or unreported
    /// (sharing files requires declaring `dev.rune.RuneShareProvider` in `AndroidManifest.xml`).
    /// `on_done` runs, as an action on a later frame, with what the user did ([`ShareResult`]). A
    /// share asked for while a sheet is up is refused with [`ShareError::Busy`], and an empty
    /// share is refused with [`ShareError::Empty`].
    ///
    /// ```
    /// # use rune::{El, Share, Tx, el};
    /// # struct App { shared_to: Option<String> }
    /// # fn button() -> El {
    /// el()
    ///     .key("share")
    ///     .on_press(|_: &mut App, tx: &mut Tx| {
    ///         tx.share(Share::new().url("https://example.com/"), "share", |s: &mut App, result, _| {
    ///             s.shared_to = result.ok().flatten();
    ///         });
    ///     })
    /// # }
    /// ```
    pub fn share<S: 'static>(
        &mut self,
        share: Share,
        anchor: impl Into<PopupAnchor>,
        on_done: impl FnOnce(&mut S, ShareResult, &mut Tx) + 'static,
    ) {
        let on_done: DoneFn = Box::new(move |s, result, tx| {
            if let Some(s) = s.cast::<S>() {
                on_done(s, result, tx);
            }
        });
        self.push_share(share, anchor.into(), on_done);
    }

    /// Non-generic body of [`Self::share`], shared by every app state and anchor type.
    fn push_share(&mut self, share: Share, anchor: PopupAnchor, on_done: DoneFn) {
        crate::el::used::mark_share();
        self.cold_mut().shares.push(Call(Rc::new(RefCell::new(Some(Request { share, anchor, on_done })))));
    }
}

impl Default for Share {
    fn default() -> Self {
        crate::el::used::mark_share();
        Self {
            title: None,
            text: None,
            url: None,
            files: Vec::new(),
        }
    }
}
