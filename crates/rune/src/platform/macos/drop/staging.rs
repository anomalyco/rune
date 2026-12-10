//! Pasteboard UTI inspection, temporary image staging, and asynchronous file-promise join state
//! for macOS window drag-and-drop (`platform/macos/drop.rs`).

use std::path::{Path, PathBuf};

use objc2::rc::Retained;
use objc2::{class, msg_send};
use objc2_app_kit::{NSPasteboard, NSPasteboardItem};
use objc2_foundation::{NSArray, NSString, NSURL};

use crate::window::FileStep;

pub(super) const FILE_URL: &str = "public.file-url";
pub(super) const UTF8_TEXT: &str = "public.utf8-plain-text";
pub(super) const PLAIN_TEXT: &str = "public.plain-text";
pub(super) const PROMISED_TYPE: &str = "com.apple.pasteboard.promised-file-content-type";
/// Image data a drop writes to a file, by pasteboard type, with the file's extension. TIFF, what
/// most Mac apps drag, is written as PNG.
const IMAGES: [(&str, &str); 6] = [
    ("public.png", "png"), ("public.jpeg", "jpg"), ("com.compuserve.gif", "gif"),
    ("org.webmproject.webp", "webp"), ("public.heic", "heic"), ("public.tiff", "png"),
];

/// What one pasteboard item gives a drop.
#[derive(Debug, PartialEq)]
pub(super) enum Item {
    File(PathBuf),
    /// A file the source writes when asked, with its type's extension when known.
    Promise(Option<&'static str>),
    /// Image data: its pasteboard type and file extension.
    Image(&'static str, &'static str),
}

impl Item {
    /// The path a drag over the window reports: the file, else a stand-in named for its type,
    /// which is all an `El::accepts_files` filter reads.
    pub(super) fn hover_path(&self) -> PathBuf {
        match self {
            Item::File(path) => path.clone(),
            Item::Promise(ext) => PathBuf::from(ext.map_or("File".into(), |e| format!("File.{e}"))),
            Item::Image(_, ext) => PathBuf::from(format!("Image.{ext}")),
        }
    }
}

pub(super) fn has_text_item(pb: &NSPasteboard) -> bool {
    pb.pasteboardItems().is_some_and(|list| {
        list.to_vec().into_iter().any(|item| {
            item.types().iter().any(|t| matches!(t.to_string().as_str(), UTF8_TEXT | PLAIN_TEXT))
        })
    })
}

pub(super) fn text_from_pasteboard(pb: &NSPasteboard) -> Option<String> {
    let list = pb.pasteboardItems()?;
    let (utf8, plain) = (NSString::from_str(UTF8_TEXT), NSString::from_str(PLAIN_TEXT));
    let mut out = String::new();
    for item in list.to_vec() {
        if let Some(s) = item.stringForType(&utf8).or_else(|| item.stringForType(&plain)) {
            let s = s.to_string();
            if !s.is_empty() {
                if !out.is_empty() { out.push('\n'); }
                out.push_str(&s);
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

pub(super) fn registered_types() -> Vec<Retained<NSString>> {
    let mut types: Vec<Retained<NSString>> = [FILE_URL, "NSFilenamesPboardType", UTF8_TEXT, PLAIN_TEXT].into_iter()
        .chain(IMAGES.iter().map(|(t, _)| *t)).map(NSString::from_str).collect();
    types.extend(promise_types());
    types
}

/// The types a file promise's item carries, new (`NSFilePromiseProvider`) and old.
fn promise_types() -> Vec<Retained<NSString>> {
    // SAFETY: a class method returning an array of strings.
    unsafe {
        let types: Retained<NSArray<NSString>> = msg_send![class!(NSFilePromiseReceiver), readableDraggedTypes];
        types.to_vec()
    }
}

/// What each item of `pb` gives a drop, in order. An item that gives nothing is left out.
pub(super) fn items(pb: &NSPasteboard) -> Vec<(Retained<NSPasteboardItem>, Item)> {
    let promises: Vec<String> = promise_types().iter().map(|t| t.to_string()).collect();
    let Some(list) = pb.pasteboardItems() else { return Vec::new() };
    list.to_vec().into_iter().filter_map(|item| {
        let types: Vec<String> = item.types().iter().map(|t| t.to_string()).collect();
        let has = |t: &str| types.iter().any(|x| x == t);
        let found = if has(FILE_URL) {
            file_path(&*item.stringForType(&NSString::from_str(FILE_URL))?).map(Item::File)
        } else if types.iter().any(|t| promises.contains(t)) {
            let uti = item.stringForType(&NSString::from_str(PROMISED_TYPE)).map(|s| s.to_string());
            Some(Item::Promise(uti.as_deref().and_then(extension)))
        } else {
            IMAGES.iter().find(|(t, _)| has(t)).map(|&(t, ext)| Item::Image(t, ext))
        };
        found.map(|f| (item, f))
    }).collect()
}

/// The path of a `file://` URL, resolving the file-reference form (`file:///.file/id=…`).
pub(crate) fn file_path(url: &NSString) -> Option<PathBuf> {
    NSURL::URLWithString(url)?.filePathURL()?.path().map(|p| PathBuf::from(p.to_string()))
}

/// A file extension for a few common types a promise names.
pub(super) fn extension(uti: &str) -> Option<&'static str> {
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

/// A new folder for one drop's files under the system's temporary folder.
pub(super) fn drop_dir() -> Option<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let stamp = crate::time::system_now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let dir = std::env::temp_dir().join("rune-drops").join(format!("{}-{stamp}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).ok().map(|_| dir)
}

/// `stem.ext` in `dir`, numbered when the name is taken.
pub(super) fn free_name(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    (1..).map(|i| dir.join(if i == 1 { format!("{stem}.{ext}") } else { format!("{stem} {i}.{ext}") }))
        .find(|p| !p.exists()).unwrap_or_else(|| dir.join(format!("{stem}.{ext}")))
}

/// The name an image takes from the URL it came from, if the item has one (a browser's image).
fn image_stem(item: &NSPasteboardItem) -> String {
    item.stringForType(&NSString::from_str("public.url"))
        .and_then(|u| url_stem(&u.to_string()))
        .unwrap_or_else(|| "Image".into())
}

pub(super) fn url_stem(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let (_, path) = rest.split(['?', '#']).next()?.split_once('/')?;
    let last = path.trim_end_matches('/').rsplit('/').next()?;
    let stem = last.rsplit_once('.').map_or(last, |(s, _)| s);
    let stem: String = stem.chars().filter(|c| !matches!(c, ':' | '\\' | '\0')).take(80).collect();
    (!stem.is_empty() && !stem.starts_with('.')).then_some(stem)
}

/// Image pasteboard bytes and filename stem copied synchronously on the main thread during
/// `-performDragOperation:` so directory creation, TIFF-to-PNG transcoding, and disk writes run
/// off the UI thread.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct StagedImage {
    pub(super) kind: &'static str,
    pub(super) ext: &'static str,
    pub(super) stem: String,
    pub(super) bytes: Vec<u8>,
}

/// One drop item captured on the main thread while the drag pasteboard is live.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum StagedEntry {
    File(PathBuf),
    Image(StagedImage),
}

/// Copies an image item's pasteboard bytes and URL-derived stem on the main thread while the drag
/// pasteboard is live. Performs no filesystem I/O or image transcoding.
pub(super) unsafe fn stage_image(item: &NSPasteboardItem, kind: &'static str, ext: &'static str) -> Option<StagedImage> {
    let data = item.dataForType(&NSString::from_str(kind))?;
    // SAFETY: `data` is retained for the duration of this call and is not mutated while borrowed.
    let bytes = unsafe { data.as_bytes_unchecked() }.to_vec();
    Some(StagedImage { kind, ext, stem: image_stem(item), bytes })
}

/// Transcodes (when TIFF) and writes one staged image into a directory obtained from `ensure_dir`,
/// calling `ensure_dir` only once bytes are ready to write so an undecodable TIFF leaves no empty
/// folder behind. Runs off the UI thread.
pub(super) fn write_staged_image_with<'a>(
    image: &StagedImage, ensure_dir: impl FnOnce() -> Option<&'a Path>,
) -> Option<PathBuf> {
    let png;
    let bytes: &[u8] = if image.kind == "public.tiff" {
        png = crate::clipboard::tiff_to_png(&image.bytes)?;
        png.png()
    } else {
        &image.bytes
    };
    let path = free_name(ensure_dir()?, &image.stem, image.ext);
    std::fs::write(&path, bytes).ok().map(|_| path)
}

/// Materializes staged files and images off the UI thread in original item order, lazily creating
/// one temporary drop directory only when an image actually has bytes ready to write.
pub(super) fn materialize_entries(entries: Vec<StagedEntry>) -> Vec<PathBuf> {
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
        }
    }
    paths
}

pub(super) fn plain_file_paths(entries: &[StagedEntry]) -> Vec<PathBuf> {
    entries.iter().filter_map(|e| match e {
        StagedEntry::File(path) => Some(path.clone()),
        StagedEntry::Image(_) => None,
    }).collect()
}

pub(super) fn drop_step(paths: Vec<PathBuf>, at: (f32, f32)) -> FileStep {
    if paths.is_empty() { FileStep::Leave } else { FileStep::Drop(paths, Some(at)) }
}

/// Offloads staged image transcoding and disk writes onto a background thread, then calls
/// `deliver` with the resulting `FileStep`.
pub(super) fn spawn_image_drop_with(
    entries: Vec<StagedEntry>, at: (f32, f32), deliver: impl FnOnce(FileStep) + Send + 'static,
) -> bool {
    std::thread::Builder::new()
        .name("rune-drop-write".into())
        .spawn(move || deliver(drop_step(materialize_entries(entries), at)))
        .is_ok()
}

pub(super) fn expected_promise_files(names_count: usize, types_count: usize) -> usize {
    if names_count > 0 { names_count } else { types_count.max(1) }
}

/// Where a `PendingDrop` stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Join {
    /// Receivers are still being asked for their files, so more pieces may be expected.
    Registering,
    /// Every piece is expected: the drop lands when the last one finishes.
    Waiting,
    /// The drop was handed on; a later piece changes nothing.
    Delivered,
}

/// Joins concurrent asynchronous drop work (a background image-writer task and/or
/// `NSFilePromiseReceiver` callbacks) into one `FileStep::Drop` preserving item order. It hands
/// the paths on once: a callback after that, or one more than expected, is ignored.
pub(super) struct PendingDrop {
    join: Join,
    /// Pieces expected; a piece can finish before `add_expected` counts it, while `Registering`.
    expected: usize,
    pub(super) finished: usize,
    leading: Vec<PathBuf>,
    promised: Vec<PathBuf>,
}

impl PendingDrop {
    /// A join waiting on `remaining` pieces.
    #[cfg(test)]
    pub(super) fn new(remaining: usize, leading: Vec<PathBuf>) -> Self {
        Self { join: Join::Waiting, expected: remaining, finished: 0, leading, promised: Vec::new() }
    }

    /// A join whose pieces are counted with `add_expected` until `finish_registering`.
    pub(super) fn registering(leading: Vec<PathBuf>) -> Self {
        Self { join: Join::Registering, expected: 0, finished: 0, leading, promised: Vec::new() }
    }

    pub(super) fn add_expected(&mut self, pieces: usize) {
        if self.join == Join::Registering { self.expected = self.expected.saturating_add(pieces); }
    }

    pub(super) fn finish_registering(&mut self) -> Option<Vec<PathBuf>> {
        if self.join == Join::Registering { self.join = Join::Waiting; }
        self.deliver_if_done()
    }

    pub(super) fn finish_leading(&mut self, leading: Vec<PathBuf>) -> Option<Vec<PathBuf>> {
        if self.join == Join::Delivered { return None; }
        self.leading = leading;
        self.complete_one()
    }

    pub(super) fn finish_promise(&mut self, path: Option<PathBuf>) -> Option<Vec<PathBuf>> {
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