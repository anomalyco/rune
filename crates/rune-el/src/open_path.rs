use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Why a local path was refused or couldn't be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenPathError {
    /// Nothing to open: the path was empty.
    Empty,
    /// Not a valid path (for example, contains an embedded NUL byte).
    Invalid,
    /// This platform cannot open or reveal local paths (for example, `wasm32` or mobile).
    Unsupported,
    /// The system couldn't open or reveal the path.
    Failed(String),
}

impl std::fmt::Display for OpenPathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("empty path"),
            Self::Invalid => f.write_str("not a valid path"),
            Self::Unsupported => f.write_str("opening local paths is not supported on this platform"),
            Self::Failed(why) => write!(f, "couldn't open the path: {why}"),
        }
    }
}
impl std::error::Error for OpenPathError {}

/// What a handler asked the system to do with a local path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathAction {
    /// Open the file or folder in its default application ([`crate::Tx::open_path`]).
    Open,
    /// Show the item selected in the system file manager ([`crate::Tx::reveal_path`]).
    Reveal,
}

impl PathAction {
    #[doc(hidden)] pub fn verb(self) -> &'static str {
        match self {
            Self::Open => "open_path",
            Self::Reveal => "reveal_path",
        }
    }
}

/// A local path request queued by [`crate::Tx::open_path`] or [`crate::Tx::reveal_path`],
/// captured by headless runs and tests via [`crate::Runtime::take_path_requests`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathRequest {
    /// The path passed to `open_path` or `reveal_path`.
    pub path: PathBuf,
    /// Whether to open the path or reveal it in the file manager.
    pub action: PathAction,
}

/// A request to open one or more local paths in a chosen application, queued by
/// [`crate::Tx::open_paths_with`] and captured by headless runs and tests via
/// [`crate::Runtime::take_open_with_requests`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenWithRequest {
    /// The executable path/name or macOS `.app` bundle path passed to `open_paths_with`.
    pub application: PathBuf,
    /// The non-empty list of local paths to open in `application`.
    pub paths: Vec<PathBuf>,
}

#[doc(hidden)] pub const SUPPORTED_PLATFORM: bool = cfg!(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android"))),
));

#[cfg(feature = "desktop-shell")]
impl crate::Tx {
    /// Open a local file or folder in the system's default application once this handler's frame
    /// is done.
    ///
    /// Unlike [`crate::Tx::open_url`], which accepts only `http:`, `https:` and `mailto:` links, this
    /// handles local filesystem paths on desktop platforms (macOS, Windows, Linux). Only syntax is
    /// checked here (`Empty`, embedded NUL -> `Invalid`, web/mobile -> `Unsupported`); the
    /// filesystem is never touched on the UI thread. Headless runs and tests open nothing; read
    /// the requests with [`crate::Runtime::take_path_requests`].
    ///
    /// ```no_run
    /// use std::path::Path;
    /// use rune::{el, Tx};
    ///
    /// let _ = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     let _ = tx.open_path(Path::new("/tmp/notes.txt"));
    /// });
    /// ```
    pub fn open_path(&mut self, path: impl AsRef<Path>) -> Result<(), OpenPathError> {
        self.queue_path(path.as_ref(), PathAction::Open)
    }

    /// Reveal a local file or folder selected in the system file manager (Finder on macOS,
    /// Explorer on Windows, the session file manager or OpenURI portal on Linux) once this
    /// handler's frame is done.
    ///
    /// Only syntax is checked here (`Empty`, embedded NUL -> `Invalid`, web/mobile ->
    /// `Unsupported`); the filesystem is never touched on the UI thread. Headless runs and tests
    /// launch nothing; read the requests with [`crate::Runtime::take_path_requests`].
    ///
    /// ```no_run
    /// use std::path::Path;
    /// use rune::{el, Tx};
    ///
    /// let _ = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     let _ = tx.reveal_path(Path::new("/tmp/notes.txt"));
    /// });
    /// ```
    pub fn reveal_path(&mut self, path: impl AsRef<Path>) -> Result<(), OpenPathError> {
        self.queue_path(path.as_ref(), PathAction::Reveal)
    }

    /// Open one or more local files or folders in a chosen application once this handler's frame
    /// is done.
    ///
    /// `application` must be an executable path/name (or, on macOS, a `.app` bundle directory
    /// path); bare macOS app names are never resolved via `open -a`. Only syntax is checked here
    /// (`Empty` if `application` is empty, `paths` is empty, or any path is empty; embedded NUL ->
    /// `Invalid`; web/mobile -> `Unsupported`); the filesystem is never touched on the UI thread.
    /// Headless runs and tests launch nothing; read the requests with
    /// [`crate::Runtime::take_open_with_requests`].
    ///
    /// ```no_run
    /// use std::path::Path;
    /// use rune::{el, Tx};
    ///
    /// let _ = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     let _ = tx.open_paths_with("/usr/bin/code", [Path::new("/tmp/notes.txt")]);
    /// });
    /// ```
    pub fn open_paths_with(
        &mut self,
        application: impl AsRef<OsStr>,
        paths: impl IntoIterator<Item = impl AsRef<Path>>,
    ) -> Result<(), OpenPathError> {
        let mut iter = paths.into_iter();
        let mut next = || iter.next().map(|p| p.as_ref().to_path_buf());
        self.queue_open_paths_with(application.as_ref(), &mut next)
    }

    fn queue_path(&mut self, path: &Path, action: PathAction) -> Result<(), OpenPathError> {
        self.cold_mut().open_paths.push(make_request(path, action, SUPPORTED_PLATFORM)?);
        Ok(())
    }

    fn queue_open_paths_with(
        &mut self,
        application: &OsStr,
        next_path: &mut dyn FnMut() -> Option<PathBuf>,
    ) -> Result<(), OpenPathError> {
        let request = make_open_with_request(application, next_path, SUPPORTED_PLATFORM)?;
        self.cold_mut().open_with_paths.push(request);
        Ok(())
    }
}


#[cfg(not(feature = "desktop-shell"))]
impl crate::Tx {
    #[inline(always)]
    pub fn open_path(&mut self, _path: impl AsRef<Path>) -> Result<(), OpenPathError> {
        if crate::hooks::offscreen_dialogs_suppressed() {
            Ok(())
        } else {
            Err(OpenPathError::Unsupported)
        }
    }

    #[inline(always)]
    pub fn reveal_path(&mut self, _path: impl AsRef<Path>) -> Result<(), OpenPathError> {
        if crate::hooks::offscreen_dialogs_suppressed() {
            Ok(())
        } else {
            Err(OpenPathError::Unsupported)
        }
    }

    #[inline(always)]
    pub fn open_paths_with(
        &mut self,
        _application: impl AsRef<OsStr>,
        _paths: impl IntoIterator<Item = impl AsRef<Path>>,
    ) -> Result<(), OpenPathError> {
        if crate::hooks::offscreen_dialogs_suppressed() {
            Ok(())
        } else {
            Err(OpenPathError::Unsupported)
        }
    }
}

#[doc(hidden)] pub fn make_request(
    path: &Path,
    action: PathAction,
    supported: bool,
) -> Result<PathRequest, OpenPathError> {
    Ok(PathRequest { path: check_for_platform(path, supported)?, action })
}


#[doc(hidden)] pub fn make_open_with_request(
    application: &OsStr,
    next_path: &mut dyn FnMut() -> Option<PathBuf>,
    supported: bool,
) -> Result<OpenWithRequest, OpenPathError> {
    if !supported {
        return Err(OpenPathError::Unsupported);
    }
    if application.is_empty() {
        return Err(OpenPathError::Empty);
    }
    if has_embedded_nul(application) {
        return Err(OpenPathError::Invalid);
    }
    let mut paths = Vec::new();
    while let Some(path) = next_path() {
        let os = path.as_os_str();
        if os.is_empty() {
            return Err(OpenPathError::Empty);
        }
        if has_embedded_nul(os) {
            return Err(OpenPathError::Invalid);
        }
        paths.push(path);
    }
    if paths.is_empty() {
        return Err(OpenPathError::Empty);
    }
    Ok(OpenWithRequest { application: PathBuf::from(application), paths })
}


#[doc(hidden)] pub fn check_for_platform(path: &Path, supported: bool) -> Result<PathBuf, OpenPathError> {
    if !supported {
        return Err(OpenPathError::Unsupported);
    }
    let os = path.as_os_str();
    if os.is_empty() {
        return Err(OpenPathError::Empty);
    }
    if has_embedded_nul(os) {
        return Err(OpenPathError::Invalid);
    }
    Ok(path.to_path_buf())
}

fn has_embedded_nul(os: &OsStr) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        os.as_bytes().contains(&0)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        os.encode_wide().any(|u| u == 0)
    }
    #[cfg(not(any(unix, windows)))]
    {
        os.to_string_lossy().contains('\0')
    }
}
