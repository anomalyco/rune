//! Pasteboard UTI inspection, temporary image/ephemeral-file staging, and asynchronous file-promise
//! join state for macOS window drag-and-drop (`platform/macos/drop.rs`).

use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use rune_objc::app_kit::{NSPasteboard, NSPasteboardItem};
use rune_objc::foundation::{NSArray, NSURL};
use rune_objc::{AnyObject, BOOL, NSString, Retained, class, from_objc_bool, lookup_class, msg_send};

fn pasteboard_items_vec(pb: &NSPasteboard) -> Vec<Retained<NSPasteboardItem>> {
    let Some(list) = pb.pasteboard_items() else { return Vec::new() };
    let count = list.count();
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        if let Some(obj) = list.object_at_index(i) {
            // SAFETY: `NSPasteboard.pasteboardItems` contains `NSPasteboardItem` instances.
            out.push(unsafe { obj.cast::<NSPasteboardItem>() });
        }
    }
    out
}

fn array_contains_nsstring(array: &NSArray, needle: &NSString) -> bool {
    // SAFETY: `needle` is a live toll-free bridged `NSString *`.
    let obj = unsafe { &*needle.as_objc_ptr() };
    array.contains_object(obj)
}

use crate::window::FileStep;

#[link(name = "UniformTypeIdentifiers", kind = "framework")]
unsafe extern "C" {}

#[doc(hidden)] pub const FILE_URL: &str = "public.file-url";
#[doc(hidden)] pub const UTF8_TEXT: &str = "public.utf8-plain-text";
#[doc(hidden)] pub const PLAIN_TEXT: &str = "public.plain-text";
#[doc(hidden)] pub const PROMISED_TYPE: &str = "com.apple.pasteboard.promised-file-content-type";
#[doc(hidden)] pub const PROMISED_NAME: &str = "com.apple.pasteboard.promised-file-name";
/// Image data a drop writes to a file, by pasteboard type, with the file's extension. TIFF, what
/// most Mac apps drag, is written as PNG.
const IMAGES: [(&str, &str); 6] = [
    ("public.png", "png"), ("public.jpeg", "jpg"), ("com.compuserve.gif", "gif"),
    ("org.webmproject.webp", "webp"), ("public.heic", "heic"), ("public.tiff", "png"),
];

/// What one pasteboard item gives a drop.
#[derive(Debug, PartialEq)]
#[doc(hidden)] pub enum Item {
    File(PathBuf),
    /// A file the source writes when asked, with its type's extension when known.
    Promise(Option<String>),
    /// Image data: its pasteboard type and file extension.
    Image(&'static str, &'static str),
}

impl Item {
    /// The path a drag over the window reports: the file, else a stand-in named for its type,
    /// which is all an `El::accepts_files` filter reads.
    #[doc(hidden)] pub fn hover_path(&self) -> PathBuf {
        match self {
            Item::File(path) => path.clone(),
            Item::Promise(Some(ext)) => PathBuf::from(format!("File.{ext}")),
            Item::Promise(None) => PathBuf::from("File"),
            Item::Image(_, ext) => PathBuf::from(format!("Image.{ext}")),
        }
    }
}

#[doc(hidden)] pub fn has_text_item(pb: &NSPasteboard) -> bool {
    let list = pasteboard_items_vec(pb);
    if list.is_empty() {
        return false;
    }
    let (utf8, plain) = (NSString::from_str(UTF8_TEXT), NSString::from_str(PLAIN_TEXT));
    list.iter().any(|item| {
        let types = item.types();
        array_contains_nsstring(&types, &utf8) || array_contains_nsstring(&types, &plain)
    })
}

#[doc(hidden)] pub fn text_from_pasteboard(pb: &NSPasteboard) -> Option<String> {
    let list = pasteboard_items_vec(pb);
    if list.is_empty() {
        return None;
    }
    let (utf8, plain) = (NSString::from_str(UTF8_TEXT), NSString::from_str(PLAIN_TEXT));
    let mut out = String::new();
    for item in &list {
        if let Some(s) = item.string_for_type(&utf8).or_else(|| item.string_for_type(&plain)) {
            let s = s.to_string_utf8();
            if !s.is_empty() {
                if !out.is_empty() { out.push('\n'); }
                out.push_str(&s);
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

#[doc(hidden)] pub fn registered_types() -> Vec<NSString> {
    let promises = promise_types();
    let mut types = Vec::with_capacity(4 + IMAGES.len() + promises.len());
    types.extend(
        [FILE_URL, "NSFilenamesPboardType", UTF8_TEXT, PLAIN_TEXT]
            .into_iter()
            .chain(IMAGES.iter().map(|(t, _)| *t))
            .map(NSString::from_str),
    );
    types.extend(promises);
    types
}

/// The types a file promise's item carries, new (`NSFilePromiseProvider`) and old.
fn promise_types() -> Vec<NSString> {
    // SAFETY: `+[NSFilePromiseReceiver readableDraggedTypes]` returns an autoreleased `NSArray<NSString *>`.
    let raw: *mut NSArray = unsafe { msg_send![class!(NSFilePromiseReceiver), readableDraggedTypes] };
    // SAFETY: Retains the returned array if non-null.
    let Some(types) = (unsafe { Retained::retain_raw(raw) }) else { return Vec::new() };
    let count = types.count();
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let Some(obj) = types.object_at_index(i) else { continue };
        // SAFETY: Verify element is an `NSString` before retaining as `NSString`.
        let is_str: BOOL = unsafe { msg_send![&*obj, isKindOfClass: class!(NSString)] };
        if from_objc_bool(is_str) {
            // SAFETY: Confirmed `NSString *` above.
            if let Some(s) = unsafe { NSString::retain_ptr(obj.as_ptr()) } {
                out.push(s);
            }
        }
    }
    out
}

fn uttype_preferred_extension(uti: &str) -> Option<String> {
    if matches!(uti, "" | "public.data" | "public.item") {
        return None;
    }
    let ut_cls = lookup_class(c"UTType")?;
    let uti_ns = NSString::from_str(uti);
    // SAFETY: `UTType` is a UniformTypeIdentifiers class; `+typeWithIdentifier:` returns a
    // nullable autoreleased `UTType *`.
    let ut_raw: *mut AnyObject = unsafe { msg_send![ut_cls, typeWithIdentifier: uti_ns.as_objc_ptr()] };
    // SAFETY: Retains the returned `UTType` if non-null.
    let ut_obj = unsafe { Retained::retain_raw(ut_raw) }?;
    // SAFETY: `-preferredFilenameExtension` returns a nullable autoreleased `NSString *`.
    let ext_raw: *const AnyObject = unsafe { msg_send![&*ut_obj, preferredFilenameExtension] };
    if ext_raw.is_null() {
        return None;
    }
    // SAFETY: `ext_raw` is a non-null `NSString *` kept alive by `ut_obj` / autorelease pool.
    let ext = unsafe { NSString::read_ptr(ext_raw) };
    (!ext.is_empty()).then_some(ext)
}

fn clean_extension(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('.');
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':')) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn path_extension(path: &Path) -> Option<String> {
    path.extension().and_then(|e| e.to_str()).and_then(clean_extension)
}

fn promised_extension(
    item: &NSPasteboardItem,
    promised_type: &NSString,
    promised_name: &NSString,
    file_url: &NSString,
) -> Option<String> {
    if let Some(uti) = item.string_for_type(promised_type).map(|s| s.to_string_utf8()) {
        if let Some(ext) = extension(&uti) {
            return Some(ext.to_owned());
        }
        if let Some(ext) = uttype_preferred_extension(&uti).and_then(|e| clean_extension(&e)) {
            return Some(ext);
        }
    }
    if let Some(name) = item.string_for_type(promised_name).map(|s| s.to_string_utf8())
        && let Some(ext) = path_extension(Path::new(&name))
    {
        return Some(ext);
    }
    item.string_for_type(file_url)
        .and_then(|u| file_path(&u))
        .and_then(|p| path_extension(&p))
}

/// What each item of `pb` gives a drop, in order. An item that gives nothing is left out.
///
/// File promises take precedence over `public.file-url` so sources like `screencaptureui`, Photos,
/// and browsers that advertise both a file promise and a transient temp URL are received through
/// `NSFilePromiseReceiver`. Missing or unreadable `public.file-url` strings fall through cleanly
/// to bare image representations instead of dropping the item.
#[doc(hidden)] pub fn items(pb: &NSPasteboard) -> Vec<(Retained<NSPasteboardItem>, Item)> {
    let list = pasteboard_items_vec(pb);
    if list.is_empty() {
        return Vec::new();
    }
    let promises = promise_types();
    let file_url = NSString::from_str(FILE_URL);
    let promised_type = NSString::from_str(PROMISED_TYPE);
    let promised_name = NSString::from_str(PROMISED_NAME);
    let image_types = IMAGES.map(|(t, ext)| (NSString::from_str(t), t, ext));
    list.into_iter()
        .filter_map(|item| {
            let types = item.types();
            let has = |needle: &NSString| array_contains_nsstring(&types, needle);
            let found = if promises.iter().any(&has) {
                Some(Item::Promise(promised_extension(&item, &promised_type, &promised_name, &file_url)))
            } else {
                has(&file_url)
                    .then(|| item.string_for_type(&file_url).and_then(|u| file_path(&u)).map(Item::File))
                    .flatten()
                    .or_else(|| {
                        image_types
                            .iter()
                            .find(|(ns, _, _)| has(ns))
                            .map(|&(_, t, ext)| Item::Image(t, ext))
                    })
            };
            found.map(|f| (item, f))
        })
        .collect()
}

/// The path of a `file://` URL, resolving the file-reference form (`file:///.file/id=…`).
#[doc(hidden)] pub fn file_path(url: &NSString) -> Option<PathBuf> {
    NSURL::with_string(url)?.file_path_url()?.path().map(|p| PathBuf::from(p.to_string_utf8()))
}

/// A file extension for a few common types a promise names.
#[doc(hidden)] pub fn extension(uti: &str) -> Option<&'static str> {
    Some(match uti {
        "public.png" => "png",
        "public.jpeg" => "jpg",
        "public.tiff" => "tiff",
        "public.heic" => "heic",
        "com.compuserve.gif" => "gif",
        "org.webmproject.webp" => "webp",
        "com.adobe.pdf" => "pdf",
        "public.plain-text" | "public.utf8-plain-text" => "txt",
        "com.apple.quicktime-movie" => "mov",
        "public.mpeg-4" => "mp4",
        _ => return None,
    })
}

/// Returns `true` when `path` points into a macOS ephemeral staging directory whose files the drag
/// source (for example `screencaptureui`, Preview, or Mail) may unlink immediately once
/// `-performDragOperation:` returns.
#[doc(hidden)] pub fn is_ephemeral_drop_path(path: &Path) -> bool {
    let parent_comps: Vec<&str> = path
        .parent()
        .into_iter()
        .flat_map(Path::components)
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();
    if parent_comps.iter().any(|&c| c == "rune-drops") {
        return false;
    }
    if parent_comps.iter().any(|&c| {
        c == "TemporaryItems"
            || c == ".TemporaryItems"
            || c == "Mail Downloads"
            || c.starts_with("NSIRD_")
            || c.starts_with("(A Document Being Saved By ")
    }) {
        return true;
    }
    if path.starts_with("/var/folders") || path.starts_with("/private/var/folders") {
        return true;
    }
    let temp_dir = std::env::temp_dir();
    if temp_dir != Path::new("/tmp")
        && temp_dir != Path::new("/private/tmp")
        && path.starts_with(&temp_dir)
    {
        return true;
    }
    parent_comps.windows(5).any(|w| {
        w[0] == "Library" && w[1] == "Containers" && !w[2].is_empty() && w[3] == "Data" && w[4] == "tmp"
    })
}

/// A new folder for one drop's files under the system's temporary folder.
#[doc(hidden)] pub fn drop_dir() -> Option<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let stamp = crate::time::system_now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let dir = std::env::temp_dir().join("rune-drops").join(format!("{}-{stamp}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).ok().map(|_| dir)
}

/// `stem.ext` in `dir`, numbered when the name is taken.
#[doc(hidden)] pub fn free_name(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    free_name_opt(dir, stem, (!ext.is_empty()).then_some(ext))
}

/// `stem` (with optional `.ext`) in `dir`, numbered when the name is taken.
#[doc(hidden)] pub fn free_name_opt(dir: &Path, stem: &str, ext: Option<&str>) -> PathBuf {
    let ext = ext.filter(|e| !e.is_empty());
    let mut name = String::with_capacity(stem.len() + ext.map_or(0, |e| e.len() + 1) + 8);
    match ext {
        Some(ext) => { write!(name, "{stem}.{ext}").ok(); }
        None => name.push_str(stem),
    }
    let mut path = dir.join(&name);
    if !path.exists() {
        return path;
    }
    for i in 2u64.. {
        name.clear();
        match ext {
            Some(ext) => { write!(name, "{stem} {i}.{ext}").ok(); }
            None => { write!(name, "{stem} {i}").ok(); }
        }
        path.set_file_name(&name);
        if !path.exists() {
            return path;
        }
    }
    path
}

/// Sanitizes an ephemeral source filename into `(stem, ext)`, stripping leading dots (so hidden
/// screenshot scratch files like `.Screenshot 2026-12-14.png` become visible) and control / path
/// separator characters.
#[doc(hidden)] pub fn snapshot_stem_and_ext(path: &Path) -> (String, Option<String>) {
    let raw = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, ':' | '\\' | '/'))
        .collect();
    let visible = cleaned.trim_start_matches('.');
    if visible.is_empty() {
        return ("File".into(), None);
    }
    match visible.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => {
            (stem.chars().take(180).collect(), Some(ext.chars().take(32).collect()))
        }
        _ => (visible.trim_end_matches('.').chars().take(180).collect(), None),
    }
}

/// The name an image takes from the URL it came from, if the item has one (a browser's image).
fn image_stem(item: &NSPasteboardItem) -> String {
    item.string_for_type(&NSString::from_str("public.url"))
        .and_then(|u| url_stem(&u.to_string_utf8()))
        .unwrap_or_else(|| "Image".into())
}

#[doc(hidden)] pub fn url_stem(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let before_query = rest.split_once(['?', '#']).map_or(rest, |(head, _)| head);
    let (_, path) = before_query.split_once('/')?;
    let last = path.trim_end_matches('/').rsplit('/').next()?;
    let stem = last.rsplit_once('.').map_or(last, |(s, _)| s);
    if stem.is_ascii()
        && stem.len() <= 80
        && !stem.bytes().any(|b| matches!(b, b':' | b'\\' | b'\0'))
    {
        return (!stem.is_empty() && !stem.starts_with('.')).then(|| stem.to_owned());
    }
    let mut out = String::with_capacity(stem.len().min(80));
    for c in stem.chars().filter(|c| !matches!(c, ':' | '\\' | '\0')).take(80) {
        out.push(c);
    }
    (!out.is_empty() && !out.starts_with('.')).then_some(out)
}

/// Image pasteboard bytes and filename stem copied synchronously on the main thread during
/// `-performDragOperation:` so directory creation, TIFF-to-PNG transcoding, and disk writes run
/// off the UI thread.
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct StagedImage {
    #[doc(hidden)] pub kind: &'static str,
    #[doc(hidden)] pub ext: &'static str,
    #[doc(hidden)] pub stem: String,
    #[doc(hidden)] pub bytes: Vec<u8>,
}

/// Open file descriptor pinning an ephemeral source file's inode synchronously during
/// `-performDragOperation:` so its contents can be streamed into `drop_dir()` off the UI thread
/// even if the source unlinks the temporary path immediately after the drag ends.
#[derive(Debug)]
#[doc(hidden)] pub struct StagedSnapshot {
    #[doc(hidden)] pub file: std::fs::File,
    #[doc(hidden)] pub stem: String,
    #[doc(hidden)] pub ext: Option<String>,
}

/// One drop item captured on the main thread while the drag pasteboard is live.
#[derive(Debug)]
#[doc(hidden)] pub enum StagedEntry {
    File(PathBuf),
    Image(StagedImage),
    Snapshot(StagedSnapshot),
}

impl StagedEntry {
    #[doc(hidden)] pub fn needs_background_write(&self) -> bool {
        matches!(self, StagedEntry::Image(_) | StagedEntry::Snapshot(_))
    }
}

/// Copies an image item's pasteboard bytes and URL-derived stem on the main thread while the drag
/// pasteboard is live. Performs no filesystem I/O or image transcoding.
#[doc(hidden)] pub unsafe fn stage_image(item: &NSPasteboardItem, kind: &'static str, ext: &'static str) -> Option<StagedImage> {
    let data = item.data_for_type(&NSString::from_str(kind))?;
    let bytes = data.to_vec();
    Some(StagedImage { kind, ext, stem: image_stem(item), bytes })
}

/// Stages the first available image representation from `IMAGES` on a live `NSPasteboardItem`.
#[doc(hidden)] pub unsafe fn stage_first_image(item: &NSPasteboardItem) -> Option<StagedImage> {
    let types = item.types();
    for (kind, ext) in IMAGES {
        let ns = NSString::from_str(kind);
        if array_contains_nsstring(&types, &ns) {
            // SAFETY: caller guarantees `item` is a live `NSPasteboardItem` on the main thread.
            if let Some(staged) = unsafe { stage_image(item, kind, ext) } {
                return Some(staged);
            }
        }
    }
    None
}

/// Opens an ephemeral drop file with `O_NOFOLLOW | O_NONBLOCK` to pin its inode synchronously on
/// the main thread without copying file bytes. Directories pass through as `StagedEntry::File`;
/// regular files become `StagedEntry::Snapshot`; vanished/unreadable/special files return `None`.
#[doc(hidden)] pub fn stage_ephemeral_file(path: &Path) -> Option<StagedEntry> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if meta.is_dir() {
        return Some(StagedEntry::File(path.to_path_buf()));
    }
    if !meta.is_file() {
        return None;
    }
    let (stem, ext) = snapshot_stem_and_ext(path);
    Some(StagedEntry::Snapshot(StagedSnapshot { file, stem, ext }))
}

/// Stages a `public.file-url` item synchronously on the main thread. Persistent paths pass through
/// untouched; ephemeral paths are pinned via `stage_ephemeral_file`, falling back to `IMAGES` on
/// the live pasteboard item if the temporary file already vanished.
#[doc(hidden)] pub unsafe fn stage_file_item(item: &NSPasteboardItem, path: &Path) -> Option<StagedEntry> {
    if !is_ephemeral_drop_path(path) {
        return Some(StagedEntry::File(path.to_path_buf()));
    }
    stage_ephemeral_file(path).or_else(|| {
        // SAFETY: caller guarantees `item` is a live `NSPasteboardItem` on the main thread.
        unsafe { stage_first_image(item) }.map(StagedEntry::Image)
    })
}

/// Rebuilds a fallback `StagedEntry` from non-promise representations (`public.file-url`, then
/// `IMAGES`) when `NSFilePromiseReceiver` setup fails.
#[doc(hidden)] pub unsafe fn stage_promise_fallback(item: &NSPasteboardItem) -> Option<StagedEntry> {
    let file_url = NSString::from_str(FILE_URL);
    if let Some(path) = item.string_for_type(&file_url).and_then(|u| file_path(&u)) {
        // SAFETY: caller guarantees `item` is a live `NSPasteboardItem` on the main thread.
        return unsafe { stage_file_item(item, &path) };
    }
    // SAFETY: caller guarantees `item` is a live `NSPasteboardItem` on the main thread.
    unsafe { stage_first_image(item) }.map(StagedEntry::Image)
}

/// Transcodes (when TIFF) and writes one staged image into a directory obtained from `ensure_dir`,
/// calling `ensure_dir` only once bytes are ready to write so an undecodable TIFF leaves no empty
/// folder behind. Runs off the UI thread.
#[doc(hidden)] pub fn write_staged_image_with<'a>(
    image: &StagedImage, ensure_dir: impl FnOnce() -> Option<&'a Path>,
) -> Option<PathBuf> {
    let png;
    let bytes: &[u8] = if image.kind == "public.tiff" {
        png = crate::overlay::runtime_hooks::shell_presenters::tiff_to_png_via_hook(&image.bytes)?;
        png.png()
    } else {
        &image.bytes
    };
    let path = free_name(ensure_dir()?, &image.stem, image.ext);
    std::fs::write(&path, bytes).ok().map(|_| path)
}

/// Streams a pinned ephemeral file snapshot into a directory obtained from `ensure_dir`, deleting
/// the partial destination file if copying fails. Runs off the UI thread.
#[doc(hidden)] pub fn write_staged_snapshot_with<'a>(
    snap: &mut StagedSnapshot, ensure_dir: impl FnOnce() -> Option<&'a Path>,
) -> Option<PathBuf> {
    let dest = free_name_opt(ensure_dir()?, &snap.stem, snap.ext.as_deref());
    let mut out = std::fs::File::create(&dest).ok()?;
    if std::io::copy(&mut snap.file, &mut out).is_err() {
        drop(out);
        std::fs::remove_file(&dest).ok();
        return None;
    }
    Some(dest)
}

/// Materializes staged files, snapshots, and images off the UI thread in original item order,
/// lazily creating one temporary drop directory only when bytes are actually ready to write.
#[doc(hidden)] pub fn materialize_entries(entries: Vec<StagedEntry>) -> Vec<PathBuf> {
    let mut dir: Option<Option<PathBuf>> = None;
    let mut paths = Vec::with_capacity(entries.len());
    for entry in entries {
        match entry {
            StagedEntry::File(path) => paths.push(path),
            StagedEntry::Image(image) => {
                if let Some(path) = write_staged_image_with(&image, || dir.get_or_insert_with(drop_dir).as_deref()) {
                    paths.push(path);
                }
            }
            StagedEntry::Snapshot(mut snap) => {
                if let Some(path) = write_staged_snapshot_with(&mut snap, || dir.get_or_insert_with(drop_dir).as_deref()) {
                    paths.push(path);
                }
            }
        }
    }
    paths
}

#[doc(hidden)] pub fn plain_file_paths(entries: &[StagedEntry]) -> Vec<PathBuf> {
    entries.iter().filter_map(|e| match e {
        StagedEntry::File(path) => Some(path.clone()),
        StagedEntry::Image(_) | StagedEntry::Snapshot(_) => None,
    }).collect()
}

#[doc(hidden)] pub fn drop_step(paths: Vec<PathBuf>, at: (f32, f32)) -> FileStep {
    if paths.is_empty() { FileStep::Leave } else { FileStep::Drop(paths, Some(at)) }
}

/// Offloads staged image transcoding and snapshot/image disk writes onto a background thread, then
/// calls `deliver` with the resulting `FileStep`.
#[doc(hidden)] pub fn spawn_image_drop_with(
    entries: Vec<StagedEntry>, at: (f32, f32), deliver: impl FnOnce(FileStep) + Send + 'static,
) -> bool {
    std::thread::Builder::new()
        .name("rune-drop-write".into())
        .spawn(move || deliver(drop_step(materialize_entries(entries), at)))
        .is_ok()
}

#[doc(hidden)] pub fn expected_promise_files(names_count: usize, types_count: usize) -> usize {
    if names_count > 0 { names_count } else { types_count.max(1) }
}

/// Where a `PendingDrop` stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Join {
    /// Receivers are still being asked for their files, so more pieces may be expected.
    Registering,
    /// Every piece is expected: the drop lands when the last one finishes.
    Waiting,
    /// The drop was handed on; a later piece changes nothing.
    Delivered,
}

/// Joins concurrent asynchronous drop work (a background image/snapshot-writer task and/or
/// `NSFilePromiseReceiver` callbacks) into one `FileStep::Drop` preserving item order. It hands
/// the paths on once: a callback after that, or one more than expected, is ignored.
#[doc(hidden)] pub struct PendingDrop {
    join: Join,
    /// Pieces expected; a piece can finish before `add_expected` counts it, while `Registering`.
    expected: usize,
    #[doc(hidden)] pub finished: usize,
    leading: Vec<PathBuf>,
    promised: Vec<PathBuf>,
}

impl PendingDrop {
    /// A join waiting on `remaining` pieces.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn new(remaining: usize, leading: Vec<PathBuf>) -> Self {
        Self { join: Join::Waiting, expected: remaining, finished: 0, leading, promised: Vec::new() }
    }

    /// A join whose pieces are counted with `add_expected` until `finish_registering`.
    #[doc(hidden)] pub fn registering(leading: Vec<PathBuf>) -> Self {
        Self { join: Join::Registering, expected: 0, finished: 0, leading, promised: Vec::new() }
    }

    #[doc(hidden)] pub fn add_expected(&mut self, pieces: usize) {
        if self.join == Join::Registering { self.expected = self.expected.saturating_add(pieces); }
    }

    #[doc(hidden)] pub fn finish_registering(&mut self) -> Option<Vec<PathBuf>> {
        if self.join == Join::Registering { self.join = Join::Waiting; }
        self.deliver_if_done()
    }

    #[doc(hidden)] pub fn finish_leading(&mut self, leading: Vec<PathBuf>) -> Option<Vec<PathBuf>> {
        if self.join == Join::Delivered { return None; }
        self.leading = leading;
        self.complete_one()
    }

    #[doc(hidden)] pub fn finish_promise(&mut self, path: Option<PathBuf>) -> Option<Vec<PathBuf>> {
        if self.join == Join::Delivered { return None; }
        self.promised.extend(path);
        self.complete_one()
    }

    fn complete_one(&mut self) -> Option<Vec<PathBuf>> {
        self.finished = self.finished.saturating_add(1);
        self.deliver_if_done()
    }

    fn deliver_if_done(&mut self) -> Option<Vec<PathBuf>> {
        if self.join != Join::Waiting || self.finished < self.expected { return None; }
        self.join = Join::Delivered;
        let mut paths = std::mem::take(&mut self.leading);
        paths.extend(std::mem::take(&mut self.promised));
        Some(paths)
    }
}
