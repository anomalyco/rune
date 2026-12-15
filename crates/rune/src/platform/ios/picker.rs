//! Platform-independent iOS document picker planning: `UTType` / extension / MIME filter mapping,
//! save filename sanitization, [`RuntimeCore`] request/answer translation, and bounded
//! security-scoped resource tracking.
//!
//! Kept free of Objective-C / UIKit types so every rule compiles and runs unit tests on all hosts.

use std::collections::VecDeque;
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;

use crate::file_dialog::filter::{FilterPattern, parse_filter_pattern};
use crate::file_dialog::{
    DialogAnswer, DialogOutcome, FileDialogError, FileDialogKind, FileDialogOptions,
};
use crate::runtime::RuntimeCore;

/// Maximum number of path-based security-scoped URLs kept active simultaneously on one `RuneView`.
/// When exceeded, the oldest entry is evicted so its `stopAccessingSecurityScopedResource` runs.
pub(crate) const MAX_ACTIVE_SCOPES: usize = 64;

/// A Uniform Type Identifier request handed to iOS `UTType` constructors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ContentTypeSpec {
    /// Standard or well-known Uniform Type Identifier (`[UTType typeWithIdentifier:]`).
    Identifier(String),
    /// Lowercase filename extension without leading dot (`[UTType typeWithFilenameExtension:]`).
    Extension(String),
    /// Concrete lowercase MIME type (`[UTType typeWithMIMEType:]`).
    MimeType(String),
}

/// A claimed iOS file dialog ready to be presented by `UIDocumentPickerViewController`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IosPickRequest {
    pub(crate) id: u64,
    pub(crate) kind: FileDialogKind,
    pub(crate) multiple: bool,
    pub(crate) handles: bool,
    pub(crate) content_types: Vec<ContentTypeSpec>,
    pub(crate) suggested_name: String,
    pub(crate) directory: Option<PathBuf>,
}

/// Enables native iOS document-picker handling on `rt` so `embed_frame::flush_requests_with`
/// leaves pending file dialogs open for `RuneView` to claim via [`take_pick`] instead of refusing
/// them as unsupported.
pub(crate) fn enable_host_file_dialogs(rt: &mut RuntimeCore) {
    rt.host.file_dialogs = true;
}

/// Claims the next pending file dialog from `rt`, if any, and translates its options into an
/// [`IosPickRequest`].
pub(crate) fn take_pick(rt: &mut RuntimeCore) -> Option<IosPickRequest> {
    let handles = rt.file_dialog_handles();
    let (id, kind, multiple, options) = rt.take_file_dialog()?;
    Some(build_request(id, kind, multiple, handles, &options))
}

/// Builds an [`IosPickRequest`] from raw dialog parameters.
pub(crate) fn build_request(
    id: u64,
    kind: FileDialogKind,
    multiple: bool,
    handles: bool,
    options: &FileDialogOptions,
) -> IosPickRequest {
    let content_types = content_types_for(kind, &options.filters);
    let suggested_name = if kind == FileDialogKind::Save {
        suggested_save_file_name(options)
    } else {
        String::new()
    };
    IosPickRequest {
        id,
        kind,
        multiple: multiple && matches!(kind, FileDialogKind::Open | FileDialogKind::Folder),
        handles,
        content_types,
        suggested_name,
        directory: options.directory.clone(),
    }
}

/// Maps `kind` and `filters` into deduplicated [`ContentTypeSpec`] values for
/// `UIDocumentPickerViewController(forOpeningContentTypes:asCopy:)`.
///
/// - [`FileDialogKind::Folder`] always resolves to `["public.folder"]`.
/// - [`FileDialogKind::Save`] returns an empty list (Save exports a placeholder URL via
///   `initForExportingURLs:asCopy:`).
/// - [`FileDialogKind::Open`] maps wildcards to `["public.item"]`, maps MIME media ranges
///   (`image/*`, `audio/*`, `video/*`, `text/*`, `font/*`, `model/*`, `application/*`) to their
///   canonical Apple UTIs, maps known extensions and MIME types to canonical UTIs so equivalent
///   entries deduplicate (`jpg`/`jpeg`/`image/jpeg` -> `public.jpeg`), and preserves custom
///   extensions/MIME types for dynamic `UTType` resolution. Empty or all-invalid filters fall back
///   to `["public.item"]` so UIKit never receives an empty array.
pub(crate) fn content_types_for(
    kind: FileDialogKind,
    filters: &[(String, Vec<String>)],
) -> Vec<ContentTypeSpec> {
    match kind {
        FileDialogKind::Folder => vec![ContentTypeSpec::Identifier("public.folder".into())],
        FileDialogKind::Save => Vec::new(),
        FileDialogKind::Open => {
            let mut specs: Vec<ContentTypeSpec> = Vec::new();
            for (_, entries) in filters {
                for raw in entries {
                    let Some(pattern) = parse_filter_pattern(raw) else {
                        continue;
                    };
                    let spec = match pattern {
                        FilterPattern::Wildcard => {
                            return vec![ContentTypeSpec::Identifier("public.item".into())];
                        }
                        FilterPattern::Mime(mime) => {
                            if let Some(uti) = mime_range_to_uti(&mime) {
                                if uti == "public.item" {
                                    return vec![ContentTypeSpec::Identifier("public.item".into())];
                                }
                                ContentTypeSpec::Identifier(uti.into())
                            } else if let Some(uti) = mime_to_uti(&mime) {
                                ContentTypeSpec::Identifier(uti.into())
                            } else {
                                ContentTypeSpec::MimeType(mime)
                            }
                        }
                        FilterPattern::Extension(mut ext) => {
                            if let Some(uti) = extension_to_uti(&ext) {
                                ContentTypeSpec::Identifier(uti.into())
                            } else {
                                ext.make_ascii_lowercase();
                                ContentTypeSpec::Extension(ext)
                            }
                        }
                    };
                    if !specs.contains(&spec) {
                        specs.push(spec);
                    }
                }
            }
            if specs.is_empty() {
                vec![ContentTypeSpec::Identifier("public.item".into())]
            } else {
                specs
            }
        }
    }
}

/// Produces a safe single-component filename for iOS Save export placeholder files.
///
/// Strips directory components, path separators, control characters, and leading dots; falls back
/// to `"Untitled"` (appending the first concrete filter extension when available).
pub(crate) fn suggested_save_file_name(options: &FileDialogOptions) -> String {
    if let Some(raw) = &options.file_name {
        let cleaned = sanitize_file_name(raw);
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    if let Some(ext) = first_filter_extension(&options.filters) {
        let mut name = String::with_capacity("Untitled.".len() + ext.len());
        name.push_str("Untitled.");
        name.push_str(&ext);
        name
    } else {
        "Untitled".into()
    }
}

fn sanitize_file_name(raw: &str) -> String {
    // Take only the last path segment if a path was supplied.
    let tail = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let clean = if tail.is_ascii() {
        !tail.bytes().any(|b| b.is_ascii_control() || b == b':')
    } else {
        !tail.chars().any(|c| c.is_control() || c == ':')
    };
    if clean {
        let trimmed = tail.trim().trim_start_matches('.').trim();
        return if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
            String::new()
        } else {
            trimmed.to_owned()
        };
    }
    let mut filtered = String::with_capacity(tail.len());
    for c in tail.chars() {
        if !c.is_control() && c != ':' {
            filtered.push(c);
        }
    }
    let trimmed = filtered.trim().trim_start_matches('.').trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        String::new()
    } else if trimmed.len() == filtered.len() {
        filtered
    } else {
        trimmed.to_owned()
    }
}

fn first_filter_extension(filters: &[(String, Vec<String>)]) -> Option<String> {
    for (_, entries) in filters {
        for raw in entries {
            if let Some(FilterPattern::Extension(mut ext)) = parse_filter_pattern(raw)
                && ext.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                ext.make_ascii_lowercase();
                return Some(ext);
            }
        }
    }
    None
}

fn mime_range_to_uti(mime: &str) -> Option<&'static str> {
    let prefix = mime.strip_suffix("/*")?;
    Some(match prefix {
        "image" => "public.image",
        "audio" => "public.audio",
        "video" => "public.movie",
        "text" => "public.text",
        "font" => "public.font",
        "model" => "public.3d-content",
        "application" => "public.data",
        _ => "public.item",
    })
}

fn mime_to_uti(mime: &str) -> Option<&'static str> {
    Some(match mime {
        // Text & structured data
        "text/plain" => "public.plain-text",
        "text/html" => "public.html",
        "text/xml" | "application/xml" => "public.xml",
        "text/csv" => "public.comma-separated-values-text",
        "text/tab-separated-values" => "public.tab-separated-values-text",
        "text/markdown" => "net.daringfireball.markdown",
        "application/json" => "public.json",
        "application/yaml" | "text/yaml" => "public.yaml",
        "application/rtf" | "text/rtf" => "public.rtf",
        "text/javascript" | "application/javascript" => "com.netscape.javascript-source",
        "text/calendar" => "com.apple.ical.ics",
        "text/vcard" => "public.vcard",
        // Images
        "image/png" => "public.png",
        "image/jpeg" => "public.jpeg",
        "image/gif" => "com.compuserve.gif",
        "image/webp" => "org.webmproject.webp",
        "image/svg+xml" => "public.svg-image",
        "image/tiff" => "public.tiff",
        "image/bmp" => "com.microsoft.bmp",
        "image/x-icon" => "com.microsoft.ico",
        "image/heic" => "public.heic",
        "image/heif" => "public.heif",
        "image/avif" => "public.avif",
        // Audio
        "audio/mpeg" => "public.mp3",
        "audio/wav" => "com.microsoft.waveform-audio",
        "audio/aiff" => "public.aiff-audio",
        "audio/aac" => "public.aac-audio",
        "audio/mp4" => "public.mpeg-4-audio",
        "audio/midi" => "public.midi-audio",
        // Video
        "video/mp4" => "public.mpeg-4",
        "video/quicktime" => "com.apple.quicktime-movie",
        "video/x-msvideo" => "public.avi",
        // Documents & archives
        "application/pdf" => "com.adobe.pdf",
        "application/zip" => "public.zip-archive",
        "application/gzip" => "org.gnu.gnu-zip-archive",
        "application/x-tar" => "public.tar-archive",
        "application/epub+zip" => "org.idpf.epub-container",
        "application/octet-stream" => "public.data",
        _ => return None,
    })
}

fn extension_to_uti(ext: &str) -> Option<&'static str> {
    let bytes = ext.as_bytes();
    if bytes.len() > 8 {
        return None;
    }
    let mut buf = [0u8; 8];
    for (dst, &b) in buf.iter_mut().zip(bytes) {
        *dst = b.to_ascii_lowercase();
    }
    Some(match &buf[..bytes.len()] {
        // Text & structured data
        b"txt" | b"text" => "public.plain-text",
        b"html" | b"htm" => "public.html",
        b"xml" => "public.xml",
        b"csv" => "public.comma-separated-values-text",
        b"tsv" => "public.tab-separated-values-text",
        b"md" | b"markdown" => "net.daringfireball.markdown",
        b"json" => "public.json",
        b"yaml" | b"yml" => "public.yaml",
        b"rtf" => "public.rtf",
        b"js" | b"mjs" | b"cjs" => "com.netscape.javascript-source",
        b"ics" => "com.apple.ical.ics",
        b"vcf" => "public.vcard",
        // Images
        b"png" => "public.png",
        b"jpg" | b"jpeg" => "public.jpeg",
        b"gif" => "com.compuserve.gif",
        b"webp" => "org.webmproject.webp",
        b"svg" => "public.svg-image",
        b"tif" | b"tiff" => "public.tiff",
        b"bmp" => "com.microsoft.bmp",
        b"ico" => "com.microsoft.ico",
        b"heic" => "public.heic",
        b"heif" => "public.heif",
        b"avif" => "public.avif",
        // Audio
        b"mp3" => "public.mp3",
        b"wav" => "com.microsoft.waveform-audio",
        b"aif" | b"aiff" => "public.aiff-audio",
        b"aac" => "public.aac-audio",
        b"m4a" => "public.mpeg-4-audio",
        b"mid" | b"midi" => "public.midi-audio",
        // Video
        b"mp4" | b"m4v" => "public.mpeg-4",
        b"mov" => "com.apple.quicktime-movie",
        b"avi" => "public.avi",
        // Documents & archives
        b"pdf" => "com.adobe.pdf",
        b"zip" => "public.zip-archive",
        b"gz" | b"gzip" => "org.gnu.gnu-zip-archive",
        b"tar" => "public.tar-archive",
        b"epub" => "org.idpf.epub-container",
        _ => return None,
    })
}

/// Converts picked paths into the matching [`DialogOutcome`] for a path-based request.
pub(crate) fn paths_outcome(multiple: bool, paths: Option<Vec<PathBuf>>) -> DialogOutcome {
    match paths {
        None => Ok(if multiple {
            DialogAnswer::Many(None)
        } else {
            DialogAnswer::Single(None)
        }),
        Some(list) if list.is_empty() => Ok(if multiple {
            DialogAnswer::Many(None)
        } else {
            DialogAnswer::Single(None)
        }),
        Some(list) => {
            if multiple {
                Ok(DialogAnswer::Many(Some(list)))
            } else {
                Ok(DialogAnswer::Single(list.into_iter().next()))
            }
        }
    }
}

/// Builds an error [`DialogOutcome`].
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn error_outcome(message: impl Into<String>) -> DialogOutcome {
    Err(FileDialogError(message.into()))
}

/// Bounded FIFO registry holding active security-scoped resource guards for path-based file
/// dialogs (`open_file`, `open_files`, `open_folder`, `open_folders`, `save_file`).
///
/// - Deduplicates repeated picks of the same path by moving the existing entry to the back and
///   dropping the redundant new guard (so `startAccessingSecurityScopedResource` and
///   `stopAccessingSecurityScopedResource` stay strictly 1:1).
/// - Evicts and drops the oldest entry once `capacity` is exceeded so long-running sessions never
///   exhaust iOS's per-process kernel sandbox extension limit.
pub(crate) struct SecurityScopeTracker<G> {
    capacity: usize,
    entries: VecDeque<(PathBuf, G)>,
}

impl<G> Default for SecurityScopeTracker<G> {
    fn default() -> Self {
        Self::with_capacity(MAX_ACTIVE_SCOPES)
    }
}

impl<G> SecurityScopeTracker<G> {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: VecDeque::new(),
        }
    }

    /// Registers `guard` for `path`. If `path` is already tracked, refreshes its recency and drops
    /// the duplicate `guard`; otherwise appends it and drops the oldest entry if over capacity.
    pub(crate) fn track(&mut self, path: PathBuf, guard: G) {
        if let Some(pos) = self.entries.iter().position(|(p, _)| p == &path) {
            if let Some(existing) = self.entries.remove(pos) {
                self.entries.push_back(existing);
            }
            drop(guard);
            return;
        }
        if self.entries.len() >= self.capacity {
            let _ = self.entries.pop_front();
        }
        self.entries.push_back((path, guard));
    }

    /// Returns whether `path` currently has an active guard tracked.
    #[cfg(test)]
    pub(crate) fn contains(&self, path: &Path) -> bool {
        self.entries.iter().any(|(p, _)| p.as_path() == path)
    }

    /// Number of currently tracked guards.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Drops all tracked guards (for example on view shutdown).
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Apple's `PHPickerConfigurationAssetRepresentationModeCurrent` (`NSInteger = 1`).
pub(crate) const PHPICKER_REPRESENTATION_CURRENT: isize = 1;
/// Apple's `PHPickerConfigurationAssetRepresentationModeCompatible` (`NSInteger = 2`).
pub(crate) const PHPICKER_REPRESENTATION_COMPATIBLE: isize = 2;

static PHOTO_TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A claimed iOS photo library picker request ready to be presented by `PHPickerViewController`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IosPhotoPickRequest {
    pub(crate) id: u64,
    pub(crate) filter: crate::file_dialog::PhotoFilter,
    /// `PHPickerConfiguration.selectionLimit`: `0` means unlimited, `>= 1` caps the selection.
    pub(crate) selection_limit: isize,
    pub(crate) representation: crate::file_dialog::PhotoRepresentation,
}

/// Either a `UIDocumentPickerViewController` request or a `PHPickerViewController` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum IosModalPick {
    Document(IosPickRequest),
    Photos(IosPhotoPickRequest),
}

impl IosModalPick {
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn id(&self) -> u64 {
        match self {
            Self::Document(req) => req.id,
            Self::Photos(req) => req.id,
        }
    }
}

/// Claims the next pending photo or document picker request from `rt`.
pub(crate) fn take_modal_pick(rt: &mut RuntimeCore) -> Option<IosModalPick> {
    if let Some((id, options)) = rt.take_photo_picker() {
        return Some(IosModalPick::Photos(IosPhotoPickRequest {
            id,
            filter: options.filter,
            selection_limit: phpicker_selection_limit(options.selection_limit),
            representation: options.representation,
        }));
    }
    take_pick(rt).map(IosModalPick::Document)
}

/// Maps [`PhotoRepresentation`](crate::file_dialog::PhotoRepresentation) to iOS's
/// `PHPickerConfigurationAssetRepresentationMode` raw `NSInteger` value.
pub(crate) fn phpicker_representation_mode(
    representation: crate::file_dialog::PhotoRepresentation,
) -> isize {
    match representation {
        crate::file_dialog::PhotoRepresentation::Current => PHPICKER_REPRESENTATION_CURRENT,
        crate::file_dialog::PhotoRepresentation::Compatible => PHPICKER_REPRESENTATION_COMPATIBLE,
    }
}

/// Maps `selection_limit` (`None` = unlimited, `Some(n)` = at least 1) to
/// `PHPickerConfiguration.selectionLimit` (`0` = unlimited, `>= 1` = limit).
pub(crate) fn phpicker_selection_limit(limit: Option<std::num::NonZeroUsize>) -> isize {
    match limit {
        None => 0,
        Some(n) => n.get().min(isize::MAX as usize) as isize,
    }
}

/// Selects the UTType identifier passed to
/// `NSItemProvider::loadFileRepresentationForTypeIdentifier:completionHandler:`.
pub(crate) fn preferred_photo_type_identifier(
    filter: crate::file_dialog::PhotoFilter,
    has_image: bool,
    has_movie: bool,
    first_registered: Option<&str>,
) -> String {
    let preferred = match filter {
        crate::file_dialog::PhotoFilter::Images => has_image.then_some("public.image"),
        crate::file_dialog::PhotoFilter::Videos => has_movie.then_some("public.movie"),
        crate::file_dialog::PhotoFilter::ImagesAndVideos => {
            if has_movie {
                Some("public.movie")
            } else if has_image {
                Some("public.image")
            } else {
                None
            }
        }
    };
    preferred
        .or_else(|| first_registered.filter(|s| !s.is_empty()))
        .unwrap_or("public.item")
        .to_owned()
}

/// Chooses a safe single-component filename for a copied photo asset.
///
/// Prefers the stem of `suggested_name` paired with the extension from `url_file_name` so
/// transcoded representations (e.g. HEIC -> JPEG under `PhotoRepresentation::Compatible`) keep a
/// truthful extension matching their delivered bytes.
pub(crate) fn resolve_photo_file_name(
    index: usize,
    suggested_name: Option<&str>,
    url_file_name: Option<&str>,
) -> String {
    let clean_url = url_file_name.map(sanitize_file_name).filter(|s| !s.is_empty());
    let url_ext = clean_url
        .as_deref()
        .and_then(|n| std::path::Path::new(n).extension())
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty());
    let clean_suggested = suggested_name
        .map(sanitize_file_name)
        .filter(|s| !s.is_empty());
    match (clean_suggested, url_ext) {
        (Some(name), Some(ext)) => {
            let stem = std::path::Path::new(&name)
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&name);
            let mut out = String::with_capacity(stem.len() + 1 + ext.len());
            out.push_str(stem);
            out.push('.');
            out.push_str(ext);
            out
        }
        (Some(name), None) => name,
        (None, Some(_)) | (None, None) => clean_url.unwrap_or_else(|| format!("photo-{}", index + 1)),
    }
}

/// Maps common photo/video filename extensions (ASCII case-insensitive) to MIME types.
pub(crate) fn photo_mime_for_extension(ext: &str) -> Option<&'static str> {
    let bytes = ext.as_bytes();
    if bytes.len() > 4 {
        return None;
    }
    let mut buf = [0u8; 4];
    for (dst, &b) in buf.iter_mut().zip(bytes) {
        *dst = b.to_ascii_lowercase();
    }
    match &buf[..bytes.len()] {
        b"jpg" | b"jpeg" => Some("image/jpeg"),
        b"png" => Some("image/png"),
        b"gif" => Some("image/gif"),
        b"webp" => Some("image/webp"),
        b"bmp" => Some("image/bmp"),
        b"tif" | b"tiff" => Some("image/tiff"),
        b"heic" => Some("image/heic"),
        b"heif" => Some("image/heif"),
        b"avif" => Some("image/avif"),
        b"jxl" => Some("image/jxl"),
        b"mov" => Some("video/quicktime"),
        b"mp4" | b"m4v" => Some("video/mp4"),
        b"avi" => Some("video/x-msvideo"),
        _ => None,
    }
}

struct TempPhotoFile {
    dir: PathBuf,
    path: PathBuf,
}

impl Drop for TempPhotoFile {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.dir));
    }
}

struct ScopedTempReader {
    // Declared before `_temp` so the OS file descriptor closes before removing the directory.
    file: std::fs::File,
    _temp: std::sync::Arc<TempPhotoFile>,
}

impl std::io::Read for ScopedTempReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.file.read(buf)
    }
}

struct TempPhotoProvider {
    temp: std::sync::Arc<TempPhotoFile>,
    mime: Option<&'static str>,
    size: u64,
}

impl crate::file_dialog::FileHandleProvider for TempPhotoProvider {
    fn reader(&self) -> std::io::Result<Box<dyn std::io::Read + Send>> {
        let file = std::fs::File::open(&self.temp.path)?;
        Ok(Box::new(std::io::BufReader::new(ScopedTempReader {
            file,
            _temp: std::sync::Arc::clone(&self.temp),
        })))
    }

    fn read_range(&self, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(&self.temp.path)?;
        crate::file_dialog::read_file_range(&mut file, offset, len)
    }

    fn mime(&self) -> Option<&str> {
        self.mime
    }

    fn size(&self) -> Option<u64> {
        Some(self.size)
    }
}

/// Copies `src_path` into a unique scoped temporary directory and returns a read-only
/// [`FileHandle`](crate::FileHandle) whose temporary directory is deleted once the last handle
/// clone and open reader stream drop.
pub(crate) fn copy_to_temp_photo_handle(
    src_path: &std::path::Path,
    display_name: &str,
) -> std::io::Result<crate::file_dialog::FileHandle> {
    let safe_name = sanitize_file_name(display_name);
    let file_name = if safe_name.is_empty() {
        "photo".to_owned()
    } else {
        safe_name
    };
    let seq = PHOTO_TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("rune-ios-photo-{pid}-{seq}"));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(&file_name);
    let temp = std::sync::Arc::new(TempPhotoFile { dir, path });
    let size = std::fs::copy(src_path, &temp.path)?;
    let mime = std::path::Path::new(&file_name)
        .extension()
        .and_then(|e| e.to_str())
        .and_then(photo_mime_for_extension);
    Ok(crate::file_dialog::FileHandle::from_provider(
        file_name,
        TempPhotoProvider { temp, mime, size },
    ))
}