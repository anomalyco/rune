//! Native photo library picker request and options: [`Tx::pick_photos`].
//!
//! Shares the runtime's one-open-picker slot and answer path with file dialogs
//! ([`Runtime::resolve_file_dialog_handles`](crate::Runtime::resolve_file_dialog_handles),
//! `{"type": "file-dialog", "paths": [...]}` / `{"type": "file-dialog-cancel"}` headless script
//! answers, and `--tree`'s `fileDialog` object with `"kind": "photos"`), while leaving
//! [`FileDialogKind`](super::FileDialogKind) untouched and delivering a typed
//! [`PhotoPickerError`] so callers can match [`PhotoPickerError::Unsupported`] directly.
//!
//! - **iOS**: presents `PHPickerViewController` (`PhotosUI`) without requiring photo library
//!   authorization, copying each picked `NSItemProvider` file representation on a background queue
//!   into a scoped temporary file deleted when the last [`FileHandle`] clone and open reader drop.
//! - **Android**: presents the system photo picker (`MediaStore.ACTION_PICK_IMAGES`) on API 33+
//!   and Android 11–12 with R extension version 2+ (requesting ordered multi-select on API 35+ /
//!   R extension 9+), falling back to `Intent.ACTION_OPEN_DOCUMENT` on older devices or when
//!   unavailable. Picked `content://` URIs are returned as read-only [`FileHandle`]s in pick order
//!   backed by detached `ContentResolver` file descriptors without copying.
//! - **Desktop (Windows, macOS, Linux), web, overlays, and default embedded views**:
//!   answer [`PhotoPickerError::Unsupported`].
//! - **Headless runs and tests**: keep the request open in `--tree` (`fileDialog.kind == "photos"`)
//!   until resolved via script events or `Runtime::resolve_file_dialog*`.

use std::cell::RefCell;
use std::fmt;
use std::num::NonZeroUsize;
use std::rc::Rc;

use crate::Tx;
use crate::states::StateAccess;

use super::{
    AnswerFn, Call, DialogAnswer, DialogOutcome, FileDialogError, FileDialogKind,
    FileDialogOptions, FileHandle, Request,
};

/// Which kinds of assets the system photo library picker displays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PhotoFilter {
    /// Still images only (default).
    #[default]
    Images,
    /// Videos only.
    Videos,
    /// Both still images and videos.
    ImagesAndVideos,
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl PhotoFilter {
    #[doc(hidden)] pub fn name(self) -> &'static str {
        match self {
            Self::Images => "images",
            Self::Videos => "videos",
            Self::ImagesAndVideos => "images-and-videos",
        }
    }
}

/// How the system photo library encodes picked assets before delivering them as [`FileHandle`]s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PhotoRepresentation {
    /// Request the most compatible representation so Rune apps can decode the delivered bytes
    /// directly (default).
    ///
    /// On iOS (`PHPickerConfigurationAssetRepresentationModeCompatible`), HEIC photos are
    /// transcoded to JPEG (since `rune-image` does not decode HEIC) and HEVC videos are transcoded
    /// to H.264. `Compatible` may transcode video, which can take noticeable time on long clips.
    #[default]
    Compatible,
    /// Request the asset's current representation without transcoding
    /// (`PHPickerConfigurationAssetRepresentationModeCurrent`), preserving original HEIC or MOV
    /// bytes when the caller wants them.
    Current,
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl PhotoRepresentation {
    #[doc(hidden)] pub fn name(self) -> &'static str {
        match self {
            Self::Compatible => "compatible",
            Self::Current => "current",
        }
    }
}

/// Options for [`Tx::pick_photos`].
///
/// ```
/// # use std::num::NonZeroUsize;
/// # use rune::{PhotoFilter, PhotoPickerOptions, PhotoRepresentation};
/// let opts = PhotoPickerOptions::new()
///     .filter(PhotoFilter::ImagesAndVideos)
///     .selection_limit(NonZeroUsize::new(3))
///     .representation(PhotoRepresentation::Current);
/// assert_eq!(opts.filter, PhotoFilter::ImagesAndVideos);
/// assert_eq!(opts.selection_limit, NonZeroUsize::new(3));
/// assert_eq!(opts.representation, PhotoRepresentation::Current);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhotoPickerOptions {
    /// Which asset kinds the picker shows. Defaults to [`PhotoFilter::Images`].
    pub filter: PhotoFilter,
    /// Maximum number of items the user can pick.
    ///
    /// `Some(n)` limits selection to at most `n` items (at least `1`); `None` allows unlimited
    /// selection (`0` is unrepresentable so there is only one spelling of "unlimited"). Defaults
    /// to `Some(NonZeroUsize::MIN)` (`1`).
    pub selection_limit: Option<NonZeroUsize>,
    /// Preferred representation mode for delivered files.
    ///
    /// Defaults to [`PhotoRepresentation::Compatible`]. `Compatible` may transcode video, which
    /// can take noticeable time on long clips.
    pub representation: PhotoRepresentation,
}

impl Default for PhotoPickerOptions {
    fn default() -> Self {
        crate::el::used::mark_file_dialog(); Self {
            filter: PhotoFilter::Images,
            selection_limit: Some(NonZeroUsize::MIN),
            representation: PhotoRepresentation::Compatible,
        }
    }
}

impl PhotoPickerOptions {
    /// Creates default photo picker options: images only, single selection (`Some(1)`), and
    /// [`PhotoRepresentation::Compatible`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets which asset kinds the picker shows.
    pub fn filter(mut self, filter: PhotoFilter) -> Self {
        self.filter = filter;
        self
    }

    /// Sets the maximum number of selectable items (`Some(n)` for `n >= 1`, or `None` for
    /// unlimited selection).
    pub fn selection_limit(mut self, limit: Option<NonZeroUsize>) -> Self {
        self.selection_limit = limit;
        self
    }

    /// Allows selecting any number of items (`selection_limit = None`).
    pub fn unlimited(mut self) -> Self {
        self.selection_limit = None;
        self
    }

    /// Sets the preferred asset representation mode.
    ///
    /// [`PhotoRepresentation::Compatible`] may transcode video, which can take noticeable time on
    /// long clips.
    pub fn representation(mut self, representation: PhotoRepresentation) -> Self {
        self.representation = representation;
        self
    }

    /// Returns `true` when the options permit picking more than one item.
    #[doc(hidden)] pub fn is_multiple(&self) -> bool {
        self.selection_limit.is_none_or(|n| n.get() > 1)
    }

    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn to_json(&self) -> rune_json::Value {
        let mut v = rune_json::json!({
            "kind": "photos",
            "filter": self.filter.name(),
            "representation": self.representation.name(),
            "handles": true,
        });
        if let Some(limit) = self.selection_limit {
            v["selectionLimit"] = limit.get().into();
        }
        if self.is_multiple() {
            v["multiple"] = true.into();
        }
        v
    }
}

/// Why [`Tx::pick_photos`] could not deliver picked photos.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhotoPickerError {
    /// This platform or host has no native photo library picker (desktop, web, overlays,
    /// and default embedded views).
    Unsupported,
    /// The picker could not be presented (for example another picker is already open or the window
    /// is hidden) or the platform failed while reading a selected asset.
    Failed(String),
}

impl fmt::Display for PhotoPickerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("photo library picker is not supported on this platform"),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for PhotoPickerError {}

/// What [`Tx::pick_photos`] delivers: the chosen [`FileHandle`]s, `Ok(None)` when the user
/// cancels or picks nothing (or the window closes), or a [`PhotoPickerError`].
pub type PhotoPickerResult = Result<Option<Vec<FileHandle>>, PhotoPickerError>;

#[doc(hidden)] pub fn outcome_to_photo_result(result: DialogOutcome) -> PhotoPickerResult {
    match result {
        Ok(DialogAnswer::Unsupported) => Err(PhotoPickerError::Unsupported),
        Ok(answer) => {
            let handles = answer.into_handles();
            Ok(handles.filter(|list| !list.is_empty()))
        }
        Err(FileDialogError(msg)) => Err(PhotoPickerError::Failed(msg)),
    }
}

impl Tx {
    /// Show the system photo library picker once this handler's frame finishes.
    ///
    /// On iOS this presents `PHPickerViewController` (`PhotosUI`) filtered by `options.filter`,
    /// limited to `options.selection_limit` (`None` for unlimited), and requesting
    /// `options.representation` (defaulting to [`PhotoRepresentation::Compatible`], which may
    /// transcode HEIC photos to JPEG and HEVC videos to H.264). Each picked asset is copied off
    /// the main thread into a scoped temporary file wrapped in a read-only [`FileHandle`] whose
    /// temporary directory is removed when the last handle clone and open reader drop. Dismissal
    /// or an empty selection answers `Ok(None)`.
    ///
    /// On Android this presents `MediaStore.ACTION_PICK_IMAGES` on API 33+ and Android 11–12 with
    /// R extension version 2+ (requesting ordered multi-select on API 35+ / R extension 9+),
    /// falling back to `Intent.ACTION_OPEN_DOCUMENT` on older devices or when the system picker
    /// cannot be launched. Picked `content://` URIs are delivered as read-only [`FileHandle`]s
    /// in pick order with metadata populated from `ContentResolver` and streamed directly through
    /// detached file descriptors (ignoring `options.representation`, which Android's photo picker
    /// does not expose).
    ///
    /// Desktop hosts, web, native overlays, and default embedded views answer
    /// `Err(PhotoPickerError::Unsupported)`. Headless runs expose the open request in `--tree`
    /// under `fileDialog` with `"kind": "photos"` and accept
    /// `{"type": "file-dialog", "paths": [...]}` / `{"type": "file-dialog-cancel"}` script events
    /// as well as [`Runtime::resolve_file_dialog_handles`](crate::Runtime::resolve_file_dialog_handles).
    ///
    /// Shares the single-open-picker slot with [`Tx::pick_file`] / [`Tx::open_file`]: asking while
    /// another file or photo picker is open answers `Err(PhotoPickerError::Failed(_))`.
    pub fn pick_photos<S: 'static>(
        &mut self,
        options: PhotoPickerOptions,
        on_answer: impl FnOnce(&mut S, PhotoPickerResult, &mut Tx) + 'static,
    ) {
        self.push_pick_photos(options, Box::new(move |s, result, tx| {
            // None once the playground has dropped the stage that asked.
            if let Some(s) = s.cast::<S>() {
                on_answer(s, outcome_to_photo_result(result), tx);
            }
        }));
    }

    /// [`Self::pick_photos`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can observe photo picker answers without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `on_answer` to skip cleanly if a playground stage was
    /// dropped.
    pub fn pick_photos_erased(
        &mut self,
        options: PhotoPickerOptions,
        on_answer: impl FnOnce(StateAccess<'_>, PhotoPickerResult, &mut Tx) + 'static,
    ) {
        self.push_pick_photos(options, Box::new(move |s, result, tx| {
            on_answer(StateAccess::new(s), outcome_to_photo_result(result), tx);
        }));
    }

    #[inline(never)]
    fn push_pick_photos(&mut self, options: PhotoPickerOptions, on_answer: AnswerFn) {
        crate::el::used::mark_file_dialog();
        let multiple = options.is_multiple();
        self.cold_mut().file_dialogs.push(Call(Rc::new(RefCell::new(Some(Request {
            kind: FileDialogKind::Open,
            multiple,
            handles: true,
            options: FileDialogOptions::default(),
            photos: Some(options),
            on_answer,
        })))));
    }
}
