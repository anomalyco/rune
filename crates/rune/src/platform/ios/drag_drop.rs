#![forbid(unsafe_code)]

//! Pure-Rust iOS system drag-and-drop planning, UTI <-> Rune payload mapping, bounded file/image
//! byte staging, URL sanitization, and drop-hover state tracking for `UIDragInteraction` and
//! `UIDropInteraction` on `RuneView`.
//!
//! Kept free of Objective-C / UIKit types so every rule compiles and runs unit tests on all hosts.

mod staging;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rune_transfer::clipboard::mime::{MIME_URI_LIST, media_type};
use rune_transfer::clipboard::uri_list;
use rune_transfer::drag_out::{DragItem, DragOperation, DragOperations, DragOutcome};

pub(crate) use staging::{
    LoadedDropItem, assemble_loaded_drop, create_drop_temp_dir, decode_dropped_text_bytes_capped,
    decode_dropped_url_bytes_capped, sanitize_drop_file_name, sanitize_leaf_name,
    stage_dropped_bytes_capped, stage_dropped_file_capped,
};
#[cfg(test)]
pub(crate) use staging::{copy_reader_capped, sanitize_dropped_url, write_bytes_capped};

/// UIKit `UIDropOperationCancel` (`0`).
pub(crate) const UI_DROP_OPERATION_CANCEL: usize = 0;
/// UIKit `UIDropOperationCopy` (`2`).
pub(crate) const UI_DROP_OPERATION_COPY: usize = 2;
/// UIKit `UIDropOperationMove` (`3`).
pub(crate) const UI_DROP_OPERATION_MOVE: usize = 3;

pub(crate) const UTI_UTF8_PLAIN_TEXT: &str = "public.utf8-plain-text";
pub(crate) const UTI_PLAIN_TEXT: &str = "public.plain-text";
pub(crate) const UTI_TEXT: &str = "public.text";
pub(crate) const UTI_URL: &str = "public.url";
pub(crate) const UTI_FILE_URL: &str = "public.file-url";
pub(crate) const UTI_IMAGE: &str = "public.image";
pub(crate) const UTI_PNG: &str = "public.png";
pub(crate) const UTI_JPEG: &str = "public.jpeg";
pub(crate) const UTI_HEIC: &str = "public.heic";
pub(crate) const UTI_HEIF: &str = "public.heif";
pub(crate) const UTI_GIF: &str = "com.compuserve.gif";
pub(crate) const UTI_WEBP: &str = "org.webmproject.webp";
pub(crate) const UTI_TIFF: &str = "public.tiff";
pub(crate) const UTI_DATA: &str = "public.data";

/// Maximum number of `UIDragItem` entries accepted from a single system drop session.
pub(crate) const MAX_DROP_ITEMS: usize = 64;
/// Maximum byte length copied for a single dropped file representation (64 MiB).
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub(crate) const MAX_DROP_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum byte length accepted for an in-memory dropped image payload (32 MiB, matching
/// `rune_transfer::clipboard::MAX_IMAGE_BYTES`).
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub(crate) const MAX_DROP_IMAGE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum byte length accepted for a single dropped plain-text item (4 MiB).
pub(crate) const MAX_DROP_TEXT_BYTES: usize = 4 * 1024 * 1024;
/// Maximum cumulative bytes staged across all items in one drop session (256 MiB).
pub(crate) const MAX_DROP_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

/// Concrete image UTIs ordered by preference when inspecting an `NSItemProvider`.
const IMAGE_UTIS: &[(&str, &str)] = &[
    (UTI_PNG, "png"),
    (UTI_JPEG, "jpg"),
    (UTI_HEIC, "heic"),
    (UTI_HEIF, "heif"),
    (UTI_GIF, "gif"),
    (UTI_WEBP, "webp"),
    (UTI_TIFF, "tiff"),
    ("public.svg-image", "svg"),
    ("com.microsoft.bmp", "bmp"),
    ("public.avif", "avif"),
];

/// Concrete document/media UTIs treated as file drops when `public.file-url` is absent (such as
/// items dragged from iPadOS Files).
const DOCUMENT_FILE_UTIS: &[(&str, &str)] = &[
    ("com.adobe.pdf", "pdf"),
    ("public.mpeg-4", "mp4"),
    ("com.apple.quicktime-movie", "mov"),
    ("public.movie", "mov"),
    ("public.mp3", "mp3"),
    ("public.mpeg-4-audio", "m4a"),
    ("com.microsoft.waveform-audio", "wav"),
    ("public.audio", "m4a"),
    ("public.zip-archive", "zip"),
    ("org.gnu.gnu-zip-archive", "gz"),
    ("public.tar-archive", "tar"),
    ("public.archive", "zip"),
    ("public.json", "json"),
    ("public.comma-separated-values-text", "csv"),
    ("public.xml", "xml"),
    ("public.html", "html"),
    ("public.rtf", "rtf"),
    ("net.daringfireball.markdown", "md"),
];

/// How one dropped `NSItemProvider` will be loaded during `performDrop:`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DropItemKind {
    File {
        type_id: String,
        ext: Option<&'static str>,
    },
    Image {
        type_id: String,
        ext: &'static str,
    },
    Url,
    Text {
        type_id: String,
    },
}

/// Loading plan and hover metadata for a single `UIDragItem` in a `UIDropSession`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DropItemPlan {
    pub(crate) kind: DropItemKind,
    pub(crate) suggested_name: Option<String>,
}

impl DropItemPlan {
    /// Synthetic path reported to `El::accepts_files` / `El::accepts_extensions` during hover
    /// before `performDrop:` materializes bytes.
    pub(crate) fn hover_path(&self) -> Option<PathBuf> {
        match &self.kind {
            DropItemKind::File { ext, .. } => {
                let name = self
                    .suggested_name
                    .as_deref()
                    .map(sanitize_leaf_name)
                    .filter(|s| !s.is_empty());
                Some(match (name, ext) {
                    (Some(n), Some(e)) if Path::new(&n).extension().is_none() => {
                        PathBuf::from(format!("{n}.{e}"))
                    }
                    (Some(n), _) => PathBuf::from(n),
                    (None, Some(e)) => PathBuf::from(format!("File.{e}")),
                    (None, None) => PathBuf::from("File"),
                })
            }
            DropItemKind::Image { ext, .. } => {
                let name = self
                    .suggested_name
                    .as_deref()
                    .map(sanitize_leaf_name)
                    .filter(|s| !s.is_empty());
                Some(match name {
                    Some(n) if Path::new(&n).extension().is_some() => PathBuf::from(n),
                    Some(n) => PathBuf::from(format!("{n}.{ext}")),
                    None => PathBuf::from(format!("Image.{ext}")),
                })
            }
            DropItemKind::Url | DropItemKind::Text { .. } => None,
        }
    }
}

/// High-level payload shape carried by a `UIDropSession` during hover.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DropSessionKind {
    Unsupported,
    Files(Vec<PathBuf>),
    Text,
    FilesAndText(Vec<PathBuf>),
}

/// Maps a known Apple UTI to its canonical lowercase file extension.
pub(crate) fn extension_for_uti(uti: &str) -> Option<&'static str> {
    if let Some(&(_, ext)) = IMAGE_UTIS.iter().find(|&&(u, _)| u == uti) {
        return Some(ext);
    }
    if uti == UTI_IMAGE {
        return Some("png");
    }
    if let Some(&(_, ext)) = DOCUMENT_FILE_UTIS.iter().find(|&&(u, _)| u == uti) {
        return Some(ext);
    }
    match uti {
        UTI_UTF8_PLAIN_TEXT | UTI_PLAIN_TEXT | UTI_TEXT => Some("txt"),
        _ => None,
    }
}

/// Maps a lowercase filename extension to its canonical Apple UTI for outgoing drag items.
pub(crate) fn uti_for_extension(ext: &str) -> Option<&'static str> {
    let bytes = ext.as_bytes();
    if bytes.is_empty() || bytes.len() > 8 {
        return None;
    }
    let mut buf = [0u8; 8];
    for (dst, &b) in buf.iter_mut().zip(bytes) {
        *dst = b.to_ascii_lowercase();
    }
    Some(match &buf[..bytes.len()] {
        b"txt" | b"text" => UTI_UTF8_PLAIN_TEXT,
        b"html" | b"htm" => "public.html",
        b"xml" => "public.xml",
        b"csv" => "public.comma-separated-values-text",
        b"md" | b"markdown" => "net.daringfireball.markdown",
        b"json" => "public.json",
        b"rtf" => "public.rtf",
        b"png" => UTI_PNG,
        b"jpg" | b"jpeg" => UTI_JPEG,
        b"gif" => UTI_GIF,
        b"webp" => UTI_WEBP,
        b"svg" => "public.svg-image",
        b"tif" | b"tiff" => UTI_TIFF,
        b"bmp" => "com.microsoft.bmp",
        b"heic" => UTI_HEIC,
        b"heif" => UTI_HEIF,
        b"avif" => "public.avif",
        b"mp3" => "public.mp3",
        b"wav" => "com.microsoft.waveform-audio",
        b"m4a" => "public.mpeg-4-audio",
        b"mp4" | b"m4v" => "public.mpeg-4",
        b"mov" => "com.apple.quicktime-movie",
        b"pdf" => "com.adobe.pdf",
        b"zip" => "public.zip-archive",
        b"gz" | b"gzip" => "org.gnu.gnu-zip-archive",
        b"tar" => "public.tar-archive",
        _ => return None,
    })
}

/// Maps a concrete MIME type to its canonical Apple UTI for outgoing drag items.
pub(crate) fn uti_for_mime(mime: &str) -> Option<&'static str> {
    let mt = media_type(mime);
    if mt.eq_ignore_ascii_case("text/plain") { return Some(UTI_UTF8_PLAIN_TEXT); }
    if mt.eq_ignore_ascii_case("text/html") { return Some("public.html"); }
    if mt.eq_ignore_ascii_case("text/xml") || mt.eq_ignore_ascii_case("application/xml") { return Some("public.xml"); }
    if mt.eq_ignore_ascii_case("text/csv") { return Some("public.comma-separated-values-text"); }
    if mt.eq_ignore_ascii_case("text/markdown") { return Some("net.daringfireball.markdown"); }
    if mt.eq_ignore_ascii_case("application/json") { return Some("public.json"); }
    if mt.eq_ignore_ascii_case("text/rtf") || mt.eq_ignore_ascii_case("application/rtf") { return Some("public.rtf"); }
    if mt.eq_ignore_ascii_case("image/png") { return Some(UTI_PNG); }
    if mt.eq_ignore_ascii_case("image/jpeg") { return Some(UTI_JPEG); }
    if mt.eq_ignore_ascii_case("image/gif") { return Some(UTI_GIF); }
    if mt.eq_ignore_ascii_case("image/webp") { return Some(UTI_WEBP); }
    if mt.eq_ignore_ascii_case("image/svg+xml") { return Some("public.svg-image"); }
    if mt.eq_ignore_ascii_case("image/tiff") { return Some(UTI_TIFF); }
    if mt.eq_ignore_ascii_case("image/heic") { return Some(UTI_HEIC); }
    if mt.eq_ignore_ascii_case("image/heif") { return Some(UTI_HEIF); }
    if mt.eq_ignore_ascii_case("application/pdf") { return Some("com.adobe.pdf"); }
    if mt.eq_ignore_ascii_case("video/mp4") { return Some("public.mpeg-4"); }
    if mt.eq_ignore_ascii_case("video/quicktime") { return Some("com.apple.quicktime-movie"); }
    if mt.eq_ignore_ascii_case("audio/mpeg") { return Some("public.mp3"); }
    if mt.eq_ignore_ascii_case("audio/wav") { return Some("com.microsoft.waveform-audio"); }
    if mt.eq_ignore_ascii_case("application/zip") { return Some("public.zip-archive"); }
    if mt.eq_ignore_ascii_case("application/octet-stream") { return Some(UTI_DATA); }
    None
}

/// Returns `true` when `uti` equals `ancestor` or is a well-known Apple UTI subtype of
/// `ancestor`.
pub(crate) fn uti_conforms_to(uti: &str, ancestor: &str) -> bool {
    if uti == ancestor {
        return true;
    }
    match ancestor {
        UTI_IMAGE => {
            IMAGE_UTIS.iter().any(|&(u, _)| u == uti)
                || matches!(
                    uti,
                    "public.camera-raw-image"
                        | "com.adobe.photoshop-image"
                        | "com.apple.icns"
                        | "com.microsoft.ico"
                        | "com.canon.cr2-raw-image"
                        | "com.nikon.raw-image"
                        | "com.adobe.raw-image"
                        | "com.apple.pict"
                        | "public.jpeg-2000"
                        | "public.radiance"
                        | "public.openexr-image"
                )
        }
        UTI_URL => matches!(uti, UTI_FILE_URL | "com.apple.web-internet-location"),
        UTI_PLAIN_TEXT => matches!(
            uti,
            UTI_UTF8_PLAIN_TEXT
                | "public.utf16-plain-text"
                | "public.utf16-external-plain-text"
                | "public.source-code"
                | "public.c-source"
                | "public.c-header"
                | "public.c-plus-plus-source"
                | "public.swift-source"
                | "public.objective-c-source"
                | "public.shell-script"
                | "public.python-script"
                | "public.javascript-source"
                | "public.yaml"
                | "public.css"
                | "public.tab-separated-values-text"
                | "public.utf8-tab-separated-values-text"
                | "public.comma-separated-values-text"
                | "net.daringfireball.markdown"
        ),
        UTI_TEXT => {
            uti == UTI_PLAIN_TEXT
                || uti_conforms_to(uti, UTI_PLAIN_TEXT)
                || matches!(
                    uti,
                    "public.html"
                        | "public.xml"
                        | "public.rtf"
                        | "public.json"
                        | "com.apple.flat-rtfd"
                        | "com.apple.rtfd"
                )
        }
        "public.movie" => matches!(
            uti,
            "public.mpeg-4"
                | "com.apple.quicktime-movie"
                | "public.mpeg"
                | "public.avi"
                | "com.apple.m4v-video"
                | "public.mpeg-2-video"
                | "public.mpeg-2-transport-stream"
        ),
        "public.audio" => matches!(
            uti,
            "public.mp3"
                | "public.mpeg-4-audio"
                | "com.microsoft.waveform-audio"
                | "public.aiff-audio"
                | "public.aifc-audio"
                | "org.xiph.flac"
                | "public.ac3-audio"
                | "com.apple.coreaudio-format"
        ),
        "public.archive" => matches!(
            uti,
            "public.zip-archive"
                | "org.gnu.gnu-zip-archive"
                | "public.tar-archive"
                | "public.bzip2-archive"
                | "org.7-zip.7-zip-archive"
                | "com.apple.bom-compressed-cpio"
        ),
        _ => false,
    }
}

/// Classifies one `NSItemProvider` using its registered type identifiers and a UTI conformance
/// predicate (on iOS: `NSItemProvider.hasItemConformingToTypeIdentifier:`).
///
/// Using the same conformance-aware classifier across `canHandleSession:`, `sessionDidUpdate:`
/// (hover), and `performDrop:` keeps subtype UTIs (such as subtypes conforming to
/// `public.plain-text`, `public.image`, or `public.url`) consistent across all three phases.
pub(crate) fn classify_provider_with_conformance(
    utis: &[&str],
    suggested_name: Option<&str>,
    conforms: impl Fn(&str) -> bool,
) -> Option<DropItemPlan> {
    let suggested = suggested_name
        .map(sanitize_leaf_name)
        .filter(|s| !s.is_empty());
    let has_exact = |needle: &str| utis.contains(&needle);
    let matches = |needle: &str| {
        has_exact(needle)
            || utis.iter().any(|&uti| uti_conforms_to(uti, needle))
            || conforms(needle)
    };

    let exact_image = IMAGE_UTIS.iter().find(|&&(uti, _)| has_exact(uti)).copied();
    let is_image = exact_image.is_some() || matches(UTI_IMAGE);
    let concrete_image = exact_image.or_else(|| {
        is_image
            .then(|| IMAGE_UTIS.iter().find(|&&(uti, _)| conforms(uti)).copied())
            .flatten()
    });
    let concrete_doc = DOCUMENT_FILE_UTIS
        .iter()
        .find(|&&(uti, _)| has_exact(uti))
        .copied()
        .or_else(|| {
            DOCUMENT_FILE_UTIS
                .iter()
                .find(|&&(uti, _)| matches(uti))
                .copied()
        });

    if matches(UTI_FILE_URL) {
        let (type_id, ext) = if let Some((uti, ext)) = concrete_image {
            (uti.to_owned(), Some(ext))
        } else if let Some((uti, ext)) = concrete_doc {
            (uti.to_owned(), Some(ext))
        } else {
            let ext = suggested
                .as_deref()
                .and_then(|n| Path::new(n).extension())
                .and_then(|e| e.to_str())
                .and_then(uti_for_extension)
                .and_then(extension_for_uti);
            (UTI_FILE_URL.to_owned(), ext)
        };
        return Some(DropItemPlan {
            kind: DropItemKind::File { type_id, ext },
            suggested_name: suggested,
        });
    }
    if let Some((uti, ext)) = concrete_image {
        return Some(DropItemPlan {
            kind: DropItemKind::Image { type_id: uti.to_owned(), ext },
            suggested_name: suggested,
        });
    }
    if is_image {
        return Some(DropItemPlan {
            kind: DropItemKind::Image { type_id: UTI_IMAGE.to_owned(), ext: "png" },
            suggested_name: suggested,
        });
    }
    if let Some((uti, ext)) = concrete_doc {
        return Some(DropItemPlan {
            kind: DropItemKind::File { type_id: uti.to_owned(), ext: Some(ext) },
            suggested_name: suggested,
        });
    }
    if matches(UTI_URL) {
        return Some(DropItemPlan {
            kind: DropItemKind::Url,
            suggested_name: suggested,
        });
    }
    for text_uti in [UTI_UTF8_PLAIN_TEXT, UTI_PLAIN_TEXT, UTI_TEXT] {
        if matches(text_uti) {
            return Some(DropItemPlan {
                kind: DropItemKind::Text { type_id: text_uti.to_owned() },
                suggested_name: suggested,
            });
        }
    }
    None
}

/// Classifies one `NSItemProvider`'s registered type identifiers using pure-Rust UTI conformance
/// rules.
#[cfg(test)]
pub(crate) fn classify_provider_utis(
    utis: &[&str],
    suggested_name: Option<&str>,
) -> Option<DropItemPlan> {
    classify_provider_with_conformance(utis, suggested_name, |_| false)
}

/// Decides whether `dropInteraction:canHandleSession:` should accept a session given whether at
/// least one item classified as supported, drop target presence, and local-drag policy.
pub(crate) fn can_handle_session(
    has_supported_item: bool,
    has_drop_targets: bool,
    is_local_session: bool,
    local_within_app: bool,
) -> bool {
    has_supported_item && has_drop_targets && (!is_local_session || local_within_app)
}

/// Decides whether `dropInteraction:canHandleSession:` should accept a session carrying `utis`.
#[cfg(test)]
pub(crate) fn can_handle_session_utis(
    utis: &[&str],
    has_drop_targets: bool,
    is_local_session: bool,
    local_within_app: bool,
) -> bool {
    can_handle_session(
        classify_provider_utis(utis, None).is_some(),
        has_drop_targets,
        is_local_session,
        local_within_app,
    )
}

/// Summarizes pre-classified [`DropItemPlan`] items into a [`DropSessionKind`] for hover
/// targeting, enforcing [`MAX_DROP_ITEMS`].
pub(crate) fn plan_drop_session_from_plans(
    plans: impl IntoIterator<Item = DropItemPlan>,
) -> DropSessionKind {
    let mut paths = Vec::new();
    let mut has_text = false;
    for plan in plans.into_iter().take(MAX_DROP_ITEMS) {
        if let Some(path) = plan.hover_path() {
            paths.push(path);
        } else {
            has_text = true;
        }
    }
    match (paths.is_empty(), has_text) {
        (true, false) => DropSessionKind::Unsupported,
        (true, true) => DropSessionKind::Text,
        (false, false) => DropSessionKind::Files(paths),
        (false, true) => DropSessionKind::FilesAndText(paths),
    }
}

/// Summarizes a `UIDropSession`'s items into a [`DropSessionKind`] for hover targeting.
#[cfg(test)]
pub(crate) fn plan_drop_session(items: &[(&[&str], Option<&str>)]) -> DropSessionKind {
    plan_drop_session_from_plans(
        items
            .iter()
            .take(MAX_DROP_ITEMS)
            .filter_map(|&(utis, suggested)| classify_provider_utis(utis, suggested)),
    )
}

/// Maps `UIDropSession.allowsMoveOperation` to Rune's [`DragOperations`] mask.
#[inline]
pub(crate) const fn allowed_operations(allows_move: bool) -> DragOperations {
    if allows_move {
        DragOperations::COPY.union(DragOperations::MOVE)
    } else {
        DragOperations::COPY
    }
}

/// Maps Rune's resolved [`DragOperation`] to UIKit's `UIDropOperation` raw `NSUInteger`.
#[inline]
pub(crate) const fn drop_operation_to_uikit(op: Option<DragOperation>) -> usize {
    match op {
        None => UI_DROP_OPERATION_CANCEL,
        Some(DragOperation::Move) => UI_DROP_OPERATION_MOVE,
        Some(_) => UI_DROP_OPERATION_COPY,
    }
}

/// Maps UIKit's `UIDropOperation` from `dragInteraction:session:didEndWithOperation:` to Rune's
/// [`DragOutcome`].
#[inline]
pub(crate) const fn uikit_operation_to_outcome(raw_op: usize) -> DragOutcome {
    match raw_op {
        UI_DROP_OPERATION_COPY => DragOutcome::Copied,
        UI_DROP_OPERATION_MOVE => DragOutcome::Moved,
        _ => DragOutcome::Cancelled,
    }
}

/// Pure-Rust representation of how a [`DragItem`] maps onto iOS `UIDragItem` / `NSItemProvider`
/// entries.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DragOutPlan {
    pub(crate) files: Vec<PathBuf>,
    /// `(sanitized_name, uti)` for each promised file in insertion order.
    pub(crate) promises: Vec<(String, String)>,
    pub(crate) png: Option<Arc<[u8]>>,
    /// Sanitized, ASCII percent-encoded URL string plus optional display title.
    pub(crate) url: Option<(String, Option<String>)>,
    pub(crate) text: Option<String>,
    /// Custom `(uti, bytes)` entries converted from MIME types.
    pub(crate) custom: Vec<(String, Arc<[u8]>)>,
    pub(crate) within_app: bool,
    pub(crate) allows_move: bool,
    /// Optional PNG preview image bytes and explicit display size `(w, h)` in points.
    pub(crate) preview_png: Option<(Vec<u8>, Option<(f32, f32)>)>,
}

impl DragOutPlan {
    /// Whether this plan produces at least one `UIDragItem`.
    pub(crate) fn has_items(&self) -> bool {
        !self.files.is_empty()
            || !self.promises.is_empty()
            || self.png.is_some()
            || self.url.is_some()
            || self.text.is_some()
            || !self.custom.is_empty()
    }
}

/// Builds a [`DragOutPlan`] from a Rune [`DragItem`] for `dragInteraction:itemsForBeginningSession:`.
pub(crate) fn plan_drag_out(item: &DragItem) -> DragOutPlan {
    let files = item.paths().to_vec();
    let promises = item
        .promises()
        .iter()
        .map(|promise| {
            let uti = promise
                .mime_type()
                .and_then(uti_for_mime)
                .or_else(|| {
                    Path::new(promise.name())
                        .extension()
                        .and_then(|e| e.to_str())
                        .and_then(uti_for_extension)
                })
                .unwrap_or(UTI_DATA)
                .to_owned();
            (promise.name().to_owned(), uti)
        })
        .collect();

    let materialized = item.materialize_custom_data();
    let raw_web_url = item.url_str().map(str::to_owned).or_else(|| {
        if !files.is_empty() {
            return None;
        }
        materialized.iter().find_map(|(mime, bytes)| {
            media_type(mime)
                .eq_ignore_ascii_case(MIME_URI_LIST)
                .then(|| uri_list::parse_first_url(bytes.as_ref()))
                .flatten()
        })
    });
    let url = if files.is_empty() {
        raw_web_url.as_deref().and_then(|u| {
            let clean = uri_list::sanitize_url(u)?;
            let encoded = uri_list::percent_encode_non_ascii(clean).into_owned();
            Some((encoded, item.url_title().map(str::to_owned)))
        })
    } else {
        None
    };

    let text = item.plain_text().map(str::to_owned).or_else(|| {
        if files.is_empty() {
            url.as_ref().map(|(u, _)| u.clone())
        } else {
            None
        }
    });

    let png = item.png_data().map(Arc::<[u8]>::from);
    let custom = materialized
        .into_iter()
        .filter_map(|(mime, bytes)| {
            let uti = uti_for_mime(mime).unwrap_or(mime);
            (!uti.is_empty()).then(|| (uti.to_owned(), bytes))
        })
        .collect();

    let preview_png = item
        .drag_image()
        .filter(|img| !img.png_data().is_empty())
        .map(|img| (img.png_data().to_vec(), img.points()));

    DragOutPlan {
        files,
        promises,
        png,
        url,
        text,
        custom,
        within_app: item.drops_within_app(),
        allows_move: item.allows_move(),
        preview_png,
    }
}

/// Next runtime hover step produced by [`DropHoverTracker::update`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DropHoverStep {
    Enter {
        kind: DropSessionKind,
        at: (f32, f32),
        allowed: DragOperations,
    },
    Move {
        at: (f32, f32),
        allowed: DragOperations,
    },
}

/// Committed hover snapshot captured when `dropInteraction:performDrop:` runs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DropCommit {
    pub(crate) at: (f32, f32),
    pub(crate) allowed: DragOperations,
    pub(crate) operation: Option<DragOperation>,
}

/// Tracks one active iOS `UIDropSession`'s enter/move/exit/drop/end transitions cleanly.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DropHoverTracker {
    hovering: bool,
    last_operation: Option<DragOperation>,
}

impl DropHoverTracker {
    /// Returns whether a drop session is currently hovering over the view.
    #[cfg(test)]
    pub(crate) fn is_hovering(&self) -> bool {
        self.hovering
    }

    /// Advances the tracker for `dropInteraction:sessionDidUpdate:` at sanitized view point `at`.
    pub(crate) fn update(
        &mut self,
        kind: DropSessionKind,
        at: (f32, f32),
        allows_move: bool,
    ) -> Option<DropHoverStep> {
        if matches!(kind, DropSessionKind::Unsupported) {
            return None;
        }
        let allowed = allowed_operations(allows_move);
        if !self.hovering {
            self.hovering = true;
            Some(DropHoverStep::Enter { kind, at, allowed })
        } else {
            Some(DropHoverStep::Move { at, allowed })
        }
    }

    /// Records the latest Rune target [`DragOperation`] resolved during `sessionDidUpdate:`.
    pub(crate) fn record_operation(&mut self, op: Option<DragOperation>) {
        self.last_operation = op;
    }

    /// Transitions out of hover on `dropInteraction:sessionDidExit:`. Returns `true` if a
    /// `drag_files_leave` should be sent to Rune.
    pub(crate) fn exit(&mut self) -> bool {
        let was = self.hovering;
        self.hovering = false;
        self.last_operation = None;
        was
    }

    /// Captures the drop point and committed operation on `dropInteraction:performDrop:`.
    pub(crate) fn begin_drop(&mut self, at: (f32, f32), allows_move: bool) -> DropCommit {
        let allowed = allowed_operations(allows_move);
        let operation = self
            .last_operation
            .filter(|&op| allowed.contains(op))
            .or(Some(DragOperation::Copy));
        self.last_operation = operation;
        DropCommit {
            at,
            allowed,
            operation,
        }
    }

    /// Cleans up any remaining hover state on `dropInteraction:sessionDidEnd:`. Returns `true` if
    /// a `drag_files_leave` should be sent to Rune.
    pub(crate) fn end(&mut self) -> bool {
        let was = self.hovering;
        self.hovering = false;
        self.last_operation = None;
        was
    }
}