//! Drags from other apps onto a window, on macOS. winit's window takes only file paths, so a
//! drag carrying none was refused: the screenshot thumbnail, Photos and browsers' images send a
//! file promise, Safari and canvases bare image data. The content view becomes the window's
//! drag destination instead (a per-instance subclass, as `own_window_dragging` makes): a file
//! promise is received into a temporary folder and image data is written there as a file, so a
//! drop still reaches `El::on_drop_files` as paths. AppKit says where the drag is at every step,
//! so the host needn't sample the pointer.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSView};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSPoint, NSString, NSURL};

use crate::platform::macos::{has_subclass, kvo_observed};
use crate::window::FileStep;

struct Dest {
    /// Identifies one window's registration so a late promise from a closed window cannot land in
    /// a later window allocated at the same content view address.
    token: u64,
    steps: Vec<FileStep>,
    /// A drag this view takes is over it.
    over: bool,
    /// Active drag carries plain text only (acceptance follows `set_feedback`).
    over_text: bool,
    /// Latest runtime `DropFeedback` acceptance for an active plain-text drag.
    text_accepted: Option<bool>,
}

thread_local! {
    /// Each content view's steps since its host last took them, by the view's address.
    static DESTS: RefCell<HashMap<usize, Dest>> = RefCell::default();
    static NEXT_TOKEN: Cell<u64> = const { Cell::new(1) };
}

/// Removes a window's content view from `DESTS` when the window goes, so a later window whose
/// view reuses the same address inherits no queued drag steps or hover state.
pub(crate) struct DropTarget {
    key: usize,
    token: u64,
}

impl Drop for DropTarget {
    fn drop(&mut self) {
        unregister(self.key, self.token);
    }
}

fn register(key: usize) -> DropTarget {
    let token = NEXT_TOKEN.with(|n| {
        let next = n.get();
        n.set(next.wrapping_add(1).max(1));
        next
    });
    DESTS.with(|d| {
        d.borrow_mut().insert(key, Dest { token, steps: Vec::new(), over: false, over_text: false, text_accepted: None });
    });
    DropTarget { key, token }
}

fn unregister(key: usize, token: u64) {
    DESTS.try_with(|d| {
        let mut d = d.borrow_mut();
        if d.get(&key).is_some_and(|dest| dest.token == token) {
            d.remove(&key);
        }
    }).ok();
}

const FILE_URL: &str = "public.file-url";
const UTF8_TEXT: &str = "public.utf8-plain-text";
const PLAIN_TEXT: &str = "public.plain-text";
const PROMISED_TYPE: &str = "com.apple.pasteboard.promised-file-content-type";
/// Image data a drop writes to a file, by pasteboard type, with the file's extension. TIFF, what
/// most Mac apps drag, is written as PNG.
const IMAGES: [(&str, &str); 6] = [
    ("public.png", "png"), ("public.jpeg", "jpg"), ("com.compuserve.gif", "gif"),
    ("org.webmproject.webp", "webp"), ("public.heic", "heic"), ("public.tiff", "png"),
];

/// What one pasteboard item gives a drop.
#[derive(Debug, PartialEq)]
enum Item {
    File(PathBuf),
    /// A file the source writes when asked, with its type's extension when known.
    Promise(Option<&'static str>),
    /// Image data: its pasteboard type and file extension.
    Image(&'static str, &'static str),
}

impl Item {
    /// The path a drag over the window reports: the file, else a stand-in named for its type,
    /// which is all an `El::accepts_files` filter reads.
    fn hover_path(&self) -> PathBuf {
        match self {
            Item::File(path) => path.clone(),
            Item::Promise(ext) => PathBuf::from(ext.map_or("File".into(), |e| format!("File.{e}"))),
            Item::Image(_, ext) => PathBuf::from(format!("Image.{ext}")),
        }
    }
}

/// Installs the `RuneDrops_` subclass on `view` unless already present. Returns `false` when
/// `view` is already observed with KVO so Rune never places a subclass above KVO's.
unsafe fn subclass_view(view: &AnyObject) -> bool {
    if has_subclass(view, b"RuneDrops_") {
        return true;
    }
    // SAFETY: caller guarantees `view` is a live ObjC object on the main thread.
    if unsafe { kvo_observed(view) } {
        return false;
    }
    let base = view.class();
    let Ok(name) = std::ffi::CString::new(format!("RuneDrops_{}", base.name().to_string_lossy())) else { return false };
    let class = match ClassBuilder::new(&name, base) {
        Some(mut b) => {
            // SAFETY: each signature matches NSDraggingDestination's methods on NSView.
            unsafe {
                b.add_method(sel!(draggingEntered:), entered as unsafe extern "C" fn(_, _, _) -> _);
                b.add_method(sel!(draggingUpdated:), updated as unsafe extern "C" fn(_, _, _) -> _);
                b.add_method(sel!(draggingExited:), exited as unsafe extern "C" fn(_, _, _));
                b.add_method(sel!(prepareForDragOperation:), prepare as unsafe extern "C" fn(_, _, _) -> _);
                b.add_method(sel!(performDragOperation:), perform as unsafe extern "C" fn(_, _, _) -> _);
            }
            b.register()
        }
        None => match AnyClass::get(&name) { Some(c) => c, None => return false },
    };
    // SAFETY: only this instance's class changes, to a subclass without ivars.
    unsafe { AnyObject::set_class(view, class) };
    true
}

/// The content view of `window` takes drags of files, file promises and image data. The
/// returned guard removes the view's entry from `DESTS` when the window goes.
pub(crate) fn install(window: &winit::window::Window) -> Option<DropTarget> {
    let view = crate::platform::macos::content_view(window)?;
    let key = Retained::as_ptr(&view) as usize;
    // SAFETY: main thread (windows are created there), on winit's live content view.
    unsafe {
        if !subclass_view(&view) {
            return None;
        }
        view.registerForDraggedTypes(&NSArray::from_retained_slice(&registered_types()));
    }
    Some(register(key))
}

/// The steps of drags over `window` since the last call.
pub(crate) fn take(window: &winit::window::Window) -> Vec<FileStep> {
    let Some(view) = crate::platform::macos::content_view(window) else { return Vec::new() };
    take_key(Retained::as_ptr(&view) as usize)
}

fn take_key(key: usize) -> Vec<FileStep> {
    DESTS.with(|d| d.borrow_mut().get_mut(&key).map(|d| std::mem::take(&mut d.steps)).unwrap_or_default())
}

/// Syncs the runtime's hovered `DropFeedback` for an active plain-text drag on `window`.
pub(crate) fn set_feedback(window: &winit::window::Window, feedback: Option<&crate::el::DropFeedback>) {
    let Some(fb) = feedback else { return };
    let Some(view) = crate::platform::macos::content_view(window) else { return };
    let key = Retained::as_ptr(&view) as usize;
    let accepted = !fb.accepted_operations().is_empty();
    DESTS.with(|d| {
        if let Some(dest) = d.borrow_mut().get_mut(&key) && dest.over_text {
            dest.text_accepted = Some(accepted);
        }
    });
}

fn push_into(dest: &mut Dest, step: FileStep) {
    // A move replaces the move before it: the host wants only the latest position.
    if matches!(step, FileStep::Move(_)) && matches!(dest.steps.last(), Some(FileStep::Move(_))) { dest.steps.pop(); }
    match step {
        FileStep::Enter(..) | FileStep::EnterWith { .. } | FileStep::EnterFilesAndTextWith { .. } => {
            dest.over = true;
            dest.over_text = false;
            dest.text_accepted = None;
        }
        FileStep::EnterTextWith { .. } => {
            dest.over = true;
            dest.over_text = true;
            dest.text_accepted = None;
        }
        FileStep::Move(_) | FileStep::MoveWith { .. } => dest.over = true,
        FileStep::Drop(..)
        | FileStep::DropWith { .. }
        | FileStep::DropTextWith { .. }
        | FileStep::DropFilesAndTextWith { .. }
        | FileStep::Leave => {
            dest.over = false;
            dest.over_text = false;
            dest.text_accepted = None;
        }
    }
    dest.steps.push(step);
}

fn push(key: usize, step: FileStep) {
    DESTS.with(|d| {
        if let Some(dest) = d.borrow_mut().get_mut(&key) {
            push_into(dest, step);
        }
    });
}

fn push_for(key: usize, token: u64, step: FileStep) {
    DESTS.with(|d| {
        if let Some(dest) = d.borrow_mut().get_mut(&key).filter(|dest| dest.token == token) {
            push_into(dest, step);
        }
    });
}

fn token(key: usize) -> Option<u64> {
    DESTS.with(|d| d.borrow().get(&key).map(|d| d.token))
}

fn drag_state(key: usize) -> (bool, bool, Option<bool>) {
    DESTS.with(|d| d.borrow().get(&key).map_or((false, false, None), |d| (d.over, d.over_text, d.text_accepted)))
}

fn over(key: usize) -> bool { drag_state(key).0 }

fn clear_over(key: usize) {
    DESTS.with(|d| {
        if let Some(dest) = d.borrow_mut().get_mut(&key) {
            dest.over = false;
            dest.over_text = false;
            dest.text_accepted = None;
        }
    });
}

fn has_text_item(pb: &NSPasteboard) -> bool {
    let Some(list) = pb.pasteboardItems() else { return false };
    list.to_vec().into_iter().any(|item| {
        item.types().iter().any(|t| {
            let s = t.to_string();
            s == UTF8_TEXT || s == PLAIN_TEXT
        })
    })
}

fn text_from_pasteboard(pb: &NSPasteboard) -> Option<String> {
    let list = pb.pasteboardItems()?;
    let utf8 = NSString::from_str(UTF8_TEXT);
    let plain = NSString::from_str(PLAIN_TEXT);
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

fn registered_types() -> Vec<Retained<NSString>> {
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

/// The operation a drag gets: copy, else what the source calls generic, else none (a Rune
/// window's own drag-out offers nothing to the app).
fn operation(mask: usize) -> usize {
    const COPY: usize = 1;
    const GENERIC: usize = 4;
    if mask & COPY != 0 { COPY } else if mask & GENERIC != 0 { GENERIC } else { 0 }
}

/// What each item of `pb` gives a drop, in order. An item that gives nothing is left out.
fn items(pb: &NSPasteboard) -> Vec<(Retained<NSPasteboardItem>, Item)> {
    let promises: Vec<String> = promise_types().iter().map(|t| t.to_string()).collect();
    let Some(list) = pb.pasteboardItems() else { return Vec::new() };
    list.to_vec().into_iter().filter_map(|item| {
        let types: Vec<String> = item.types().iter().map(|t| t.to_string()).collect();
        let has = |t: &str| types.iter().any(|x| x == t);
        let found = if has(FILE_URL) {
            let url = item.stringForType(&NSString::from_str(FILE_URL))?;
            file_path(&url).map(Item::File)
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
    let url = NSURL::URLWithString(url)?;
    let url = url.filePathURL()?;
    Some(PathBuf::from(url.path()?.to_string()))
}

/// A file extension for a few common types a promise names.
fn extension(uti: &str) -> Option<&'static str> {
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
fn drop_dir() -> Option<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let stamp = crate::time::system_now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let dir = std::env::temp_dir().join("rune-drops").join(format!("{}-{stamp}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).ok().map(|_| dir)
}

/// `stem.ext` in `dir`, numbered when the name is taken.
fn free_name(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    (1..).map(|i| dir.join(if i == 1 { format!("{stem}.{ext}") } else { format!("{stem} {i}.{ext}") }))
        .find(|p| !p.exists()).unwrap_or_else(|| dir.join(format!("{stem}.{ext}")))
}

/// The name an image takes from the URL it came from, if the item has one (a browser's image).
fn image_stem(item: &NSPasteboardItem) -> String {
    let url = item.stringForType(&NSString::from_str("public.url")).map(|u| u.to_string());
    url.as_deref().and_then(url_stem).unwrap_or_else(|| "Image".into())
}

fn url_stem(url: &str) -> Option<String> {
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
struct StagedImage {
    kind: &'static str,
    ext: &'static str,
    stem: String,
    bytes: Vec<u8>,
}

/// One drop item captured on the main thread while the drag pasteboard is live.
#[derive(Debug, PartialEq, Eq)]
enum StagedEntry {
    File(PathBuf),
    Image(StagedImage),
}

/// Copies an image item's pasteboard bytes and URL-derived stem on the main thread while the drag
/// pasteboard is live. Performs no filesystem I/O or image transcoding.
unsafe fn stage_image(item: &NSPasteboardItem, kind: &'static str, ext: &'static str) -> Option<StagedImage> {
    let data = item.dataForType(&NSString::from_str(kind))?;
    // SAFETY: `data` is retained for the duration of this call and is not mutated while borrowed.
    let bytes = unsafe { data.as_bytes_unchecked() }.to_vec();
    Some(StagedImage { kind, ext, stem: image_stem(item), bytes })
}

/// Transcodes (when TIFF) and writes one staged image into a directory obtained from `ensure_dir`,
/// calling `ensure_dir` only once bytes are ready to write so an undecodable TIFF leaves no empty
/// folder behind. Runs off the UI thread.
fn write_staged_image_with<'a>(
    image: &StagedImage,
    ensure_dir: impl FnOnce() -> Option<&'a Path>,
) -> Option<PathBuf> {
    let png;
    let bytes: &[u8] = if image.kind == "public.tiff" {
        png = crate::clipboard::tiff_to_png(&image.bytes)?;
        png.png()
    } else {
        &image.bytes
    };
    let dir = ensure_dir()?;
    let path = free_name(dir, &image.stem, image.ext);
    std::fs::write(&path, bytes).ok().map(|_| path)
}

/// Materializes staged files and images off the UI thread in original item order, lazily creating
/// one temporary drop directory only when an image actually has bytes ready to write.
fn materialize_entries(entries: Vec<StagedEntry>) -> Vec<PathBuf> {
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

fn plain_file_paths(entries: &[StagedEntry]) -> Vec<PathBuf> {
    entries
        .iter()
        .filter_map(|e| match e {
            StagedEntry::File(path) => Some(path.clone()),
            StagedEntry::Image(_) => None,
        })
        .collect()
}

fn drop_step(paths: Vec<PathBuf>, at: (f32, f32)) -> FileStep {
    if paths.is_empty() { FileStep::Leave } else { FileStep::Drop(paths, Some(at)) }
}

/// A promise drop's `NSFilePromiseReceiver`s, kept until the drop lands and then released on the
/// main thread rather than on the operation queue's worker.
struct Receivers {
    _held: Vec<Retained<AnyObject>>,
}

// SAFETY: retain counts are atomic, and `Drop` hops onto the main queue whenever `Receivers`
// drops off the main thread so AppKit `NSFilePromiseReceiver`s never deallocate off main.
unsafe impl Send for Receivers {}

impl Drop for Receivers {
    fn drop(&mut self) {
        if !self._held.is_empty() && objc2::MainThreadMarker::new().is_none() {
            struct MainDrop(Vec<Retained<AnyObject>>);
            // SAFETY: moved exclusively onto the main dispatch queue to be dropped on the main thread.
            unsafe impl Send for MainDrop {}
            impl MainDrop {
                fn release(self) {
                    drop(self.0);
                }
            }
            let held = MainDrop(std::mem::take(&mut self._held));
            crate::platform::main_queue::on_main(move || held.release());
        }
    }
}

/// Delivers a completed background drop onto the main dispatch queue, waking winit's run loop so
/// `Host::flush_files` drains it on the next turn, and releases the drop's receivers there.
fn deliver_on_main(key: usize, token: u64, paths: Vec<PathBuf>, at: (f32, f32), keep: &Mutex<Option<Receivers>>) {
    let receivers = keep.lock().unwrap_or_else(|e| e.into_inner()).take();
    let step = drop_step(paths, at);
    crate::platform::main_queue::on_main(move || {
        push_for(key, token, step);
        drop(receivers);
    });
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
struct PendingDrop {
    join: Join,
    /// Pieces expected; a piece can finish before `add_expected` counts it, while `Registering`.
    expected: usize,
    finished: usize,
    leading: Vec<PathBuf>,
    promised: Vec<PathBuf>,
}

impl PendingDrop {
    /// A join waiting on `remaining` pieces.
    #[cfg(test)]
    fn new(remaining: usize, leading: Vec<PathBuf>) -> Self {
        Self { join: Join::Waiting, expected: remaining, finished: 0, leading, promised: Vec::new() }
    }

    /// A join whose pieces are counted with `add_expected` until `finish_registering`.
    fn registering(leading: Vec<PathBuf>) -> Self {
        Self { join: Join::Registering, expected: 0, finished: 0, leading, promised: Vec::new() }
    }

    fn add_expected(&mut self, pieces: usize) {
        if self.join == Join::Registering {
            self.expected = self.expected.saturating_add(pieces);
        }
    }

    fn finish_registering(&mut self) -> Option<Vec<PathBuf>> {
        if self.join == Join::Registering {
            self.join = Join::Waiting;
        }
        self.deliver_if_done()
    }

    fn finish_leading(&mut self, leading: Vec<PathBuf>) -> Option<Vec<PathBuf>> {
        if self.join == Join::Delivered {
            return None;
        }
        self.leading = leading;
        self.complete_one()
    }

    fn finish_promise(&mut self, path: Option<PathBuf>) -> Option<Vec<PathBuf>> {
        if self.join == Join::Delivered {
            return None;
        }
        self.promised.extend(path);
        self.complete_one()
    }

    fn complete_one(&mut self) -> Option<Vec<PathBuf>> {
        self.finished = self.finished.saturating_add(1);
        self.deliver_if_done()
    }

    fn deliver_if_done(&mut self) -> Option<Vec<PathBuf>> {
        if self.join != Join::Waiting || self.finished < self.expected {
            return None;
        }
        self.join = Join::Delivered;
        let mut paths = std::mem::take(&mut self.leading);
        paths.extend(std::mem::take(&mut self.promised));
        Some(paths)
    }
}

/// Offloads staged image transcoding and disk writes onto a background thread, then calls
/// `deliver` with the resulting `FileStep`.
fn spawn_image_drop_with(
    entries: Vec<StagedEntry>,
    at: (f32, f32),
    deliver: impl FnOnce(FileStep) + Send + 'static,
) -> bool {
    std::thread::Builder::new()
        .name("rune-drop-write".into())
        .spawn(move || {
            let paths = materialize_entries(entries);
            deliver(drop_step(paths, at));
        })
        .is_ok()
}

fn spawn_image_drop(key: usize, token: u64, entries: Vec<StagedEntry>, at: (f32, f32)) -> bool {
    spawn_image_drop_with(entries, at, move |step| {
        crate::platform::main_queue::on_main(move || {
            push_for(key, token, step);
        });
    })
}

/// The drag's position in `view`, in points from its top-left.
unsafe fn location(view: &NSView, info: &AnyObject) -> (f32, f32) {
    // SAFETY: `info` is a live `NSDraggingInfo` from AppKit on the main thread; `-draggingLocation` returns `NSPoint`.
    let p: NSPoint = unsafe { msg_send![info, draggingLocation] };
    let p = view.convertPoint_fromView(p, None);
    let y = if view.isFlipped() { p.y } else { view.bounds().size.height - p.y };
    (p.x as f32, y as f32)
}

fn key(view: &AnyObject) -> usize { view as *const AnyObject as usize }

unsafe fn view(this: &AnyObject) -> &NSView {
    // SAFETY: these methods are only on the content view's subclass.
    unsafe { &*(this as *const AnyObject).cast::<NSView>() }
}

unsafe fn pasteboard(info: &AnyObject) -> Retained<NSPasteboard> {
    // SAFETY: `info` is a live `NSDraggingInfo` from AppKit on the main thread; `-draggingPasteboard` returns a non-null `NSPasteboard`.
    unsafe { msg_send![info, draggingPasteboard] }
}

/// A drag entered or moved: Enter when it starts to be taken, then Move.
unsafe fn update(this: &AnyObject, info: &AnyObject) -> usize {
    autoreleasepool(|_| {
        // SAFETY: called on the main thread from AppKit drag destination callbacks; `this` is this
        // subclassed `NSView`, `info` is a live `NSDraggingInfo`, and the selectors match `NSDraggingInfo`.
        unsafe {
            let key = key(this);
            let mask: usize = msg_send![info, draggingSourceOperationMask];
            let op = operation(mask);
            let at = location(view(this), info);
            let (is_over, is_text, text_accepted) = drag_state(key);
            if op == 0 {
                if is_over { push(key, FileStep::Leave); }
                return 0;
            }
            if is_over {
                push(key, FileStep::Move(at));
                return if is_text && text_accepted == Some(false) { 0 } else { op };
            }
            let pb = pasteboard(info);
            let paths: Vec<PathBuf> = items(&pb).iter().map(|(_, item)| item.hover_path()).collect();
            if !paths.is_empty() {
                push(key, FileStep::Enter(paths, Some(at)));
                return op;
            }
            if has_text_item(&pb) {
                push(key, FileStep::EnterTextWith {
                    at,
                    mods: crate::Mods::default(),
                    allowed: crate::DragOperations::COPY,
                    operation: None,
                });
                return op;
            }
            0
        }
    })
}

/// Runs an AppKit drag callback's body. A panic answers `refused` instead of unwinding into
/// AppKit, which would abort the app.
fn contained<T>(refused: T, body: impl FnOnce() -> T) -> T {
    contained_named("drop callback", refused, body)
}

fn contained_named<T>(what: &str, refused: T, body: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).unwrap_or_else(|_| {
        eprintln!("rune: {what} panicked");
        refused
    })
}

fn expected_promise_files(names_count: usize, types_count: usize) -> usize {
    if names_count > 0 { names_count } else { types_count.max(1) }
}

fn make_promise_reader(
    key: usize,
    token: u64,
    at: (f32, f32),
    pending_files: Arc<Mutex<PendingDrop>>,
    keep_files: Arc<Mutex<Option<Receivers>>>,
    extract: impl Fn(*mut NSURL, *mut NSError) -> Option<PathBuf> + 'static,
) -> block2::RcBlock<dyn Fn(*mut NSURL, *mut NSError)> {
    block2::RcBlock::new(move |url: *mut NSURL, error: *mut NSError| {
        contained_named("file promise reader", (), || {
            let path = extract(url, error);
            let done = {
                let mut p = pending_files.lock().unwrap_or_else(|e| e.into_inner());
                p.finish_promise(path)
            };
            if let Some(paths) = done {
                deliver_on_main(key, token, paths, at, &keep_files);
            }
        });
    })
}

unsafe extern "C" fn entered(this: &AnyObject, _: Sel, info: &AnyObject) -> usize {
    // SAFETY: AppKit invokes `-draggingEntered:` on the main thread with this subclassed `NSView` and a live `NSDraggingInfo`.
    contained(0, || unsafe { update(this, info) })
}

unsafe extern "C" fn updated(this: &AnyObject, _: Sel, info: &AnyObject) -> usize {
    // SAFETY: AppKit invokes `-draggingUpdated:` on the main thread with this subclassed `NSView` and a live `NSDraggingInfo`.
    contained(0, || unsafe { update(this, info) })
}

unsafe extern "C" fn exited(this: &AnyObject, _: Sel, _info: *mut AnyObject) {
    contained((), || if over(key(this)) { push(key(this), FileStep::Leave); });
}

unsafe extern "C" fn prepare(this: &AnyObject, _: Sel, _info: &AnyObject) -> Bool {
    contained(Bool::NO, || {
        let (is_over, is_text, text_accepted) = drag_state(key(this));
        Bool::new(is_over && !(is_text && text_accepted == Some(false)))
    })
}

/// The drop: files at once, image data copied synchronously from the live pasteboard and written
/// off the UI thread, and file promises once their sources have written them, all in one
/// `FileStep::Drop`.
unsafe extern "C" fn perform(this: &AnyObject, _: Sel, info: &AnyObject) -> Bool {
    // SAFETY: AppKit invokes `-performDragOperation:` on the main thread with this subclassed
    // `NSView` and a live `NSDraggingInfo`.
    contained(Bool::NO, || unsafe { perform_drop(this, info) })
}

unsafe fn perform_drop(this: &AnyObject, info: &AnyObject) -> Bool {
    let key = key(this);
    autoreleasepool(|_| {
        // SAFETY: AppKit invokes `-performDragOperation:` on the main thread with this subclassed
        // `NSView` and a live `NSDraggingInfo`.
        unsafe {
            let at = location(view(this), info);
            let pb = pasteboard(info);
            let items = items(&pb);
            let mut entries = Vec::with_capacity(items.len());
            let mut has_images = false;
            let mut promised = false;
            for (item, found) in &items {
                match found {
                    Item::File(path) => entries.push(StagedEntry::File(path.clone())),
                    Item::Image(kind, ext) => {
                        if let Some(staged) = stage_image(item, kind, ext) {
                            entries.push(StagedEntry::Image(staged));
                            has_images = true;
                        }
                    }
                    Item::Promise(_) => promised = true,
                }
            }
            if promised && let Some(tok) = token(key) {
                match receive(key, tok, &pb, entries, has_images, at) {
                    Ok(()) => {
                        clear_over(key);
                        return Bool::YES;
                    }
                    Err(returned) => entries = returned,
                }
            }
            if has_images {
                let fallback_files = plain_file_paths(&entries);
                if let Some(tok) = token(key) && spawn_image_drop(key, tok, entries, at) {
                    clear_over(key);
                    return Bool::YES;
                }
                if !fallback_files.is_empty() {
                    push(key, FileStep::Drop(fallback_files, Some(at)));
                    return Bool::YES;
                }
                push(key, FileStep::Leave);
                return Bool::NO;
            }
            let paths = plain_file_paths(&entries);
            if paths.is_empty() {
                if drag_state(key).2 != Some(false) && let Some(text) = text_from_pasteboard(&pb) {
                    push(key, FileStep::DropTextWith {
                        text,
                        at,
                        mods: crate::Mods::default(),
                        allowed: crate::DragOperations::COPY,
                        operation: Some(crate::DragOperation::Copy),
                    });
                    return Bool::YES;
                }
                push(key, FileStep::Leave);
                return Bool::NO;
            }
            push(key, FileStep::Drop(paths, Some(at)));
            Bool::YES
        }
    })
}

/// Asks each promise's source to write its files into a temporary folder and, when staged images
/// are also present, offloads their transcoding and disk writes onto a background thread. Once
/// every asynchronous task finishes, all paths drop together at `at`.
unsafe fn receive(
    key: usize,
    token: u64,
    pb: &NSPasteboard,
    entries: Vec<StagedEntry>,
    has_images: bool,
    at: (f32, f32),
) -> Result<(), Vec<StagedEntry>> {
    // SAFETY: called on the main thread with a live `NSPasteboard`; Objective-C selectors match
    // `NSPasteboard`/`NSFilePromiseReceiver`/`NSOperationQueue`, `keep` retains every receiver
    // until the drop lands (where AppKit passes a live `NSURL` when `error` is null), and
    // `deliver_on_main` hops back to the main queue before touching thread-local state.
    unsafe {
        let Some(class) = AnyClass::get(c"NSFilePromiseReceiver") else { return Err(entries) };
        let Some(class) = Retained::<AnyObject>::retain(class as *const AnyClass as *mut AnyObject) else { return Err(entries) };
        let classes = NSArray::from_retained_slice(&[class]);
        let Some(receivers): Option<Retained<NSArray<AnyObject>>> = msg_send![pb, readObjectsForClasses: &*classes, options: &*NSDictionary::<NSString, AnyObject>::new()]
        else { return Err(entries) };
        let receivers = receivers.to_vec();
        if receivers.is_empty() { return Err(entries); }
        let Some(dir) = drop_dir() else { return Err(entries) };
        // The sources write off the main thread; staged images run on their own worker; the drop
        // is queued back on the main queue once every piece has finished, and not before every
        // receiver has been asked (a fast source can answer while the next is still being asked).
        let queue: Retained<AnyObject> = msg_send![class!(NSOperationQueue), new];
        let leading = if has_images { Vec::new() } else { plain_file_paths(&entries) };
        let pending = Arc::new(Mutex::new(PendingDrop::registering(leading)));
        pending.lock().unwrap_or_else(|e| e.into_inner()).add_expected(usize::from(has_images));
        // The receivers live until the drop lands, and go on the main thread.
        let keep = Arc::new(Mutex::new(Some(Receivers { _held: receivers.clone() })));
        let destination = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(&dir.to_string_lossy()), true);
        for receiver in &receivers {
            let reader = make_promise_reader(
                key,
                token,
                at,
                pending.clone(),
                keep.clone(),
                |url, error| {
                    if error.is_null() {
                        url.as_ref().and_then(|u| u.path()).map(|p| PathBuf::from(p.to_string()))
                    } else {
                        None
                    }
                },
            );
            let _: () = msg_send![receiver, receivePromisedFilesAtDestination: &*destination, options: &*NSDictionary::<NSString, AnyObject>::new(),
                operationQueue: &*queue, reader: &*reader];
            // `fileNames` is populated once `receivePromisedFilesAtDestination:` is called and
            // matches the actual promised files even when `fileTypes` advertises multiple UTIs.
            let types: Option<Retained<NSArray<NSString>>> = msg_send![receiver, fileTypes];
            let names: Option<Retained<NSArray<NSString>>> = msg_send![receiver, fileNames];
            let files = expected_promise_files(names.map_or(0, |n| n.count()), types.map_or(0, |t| t.count()));
            pending.lock().unwrap_or_else(|e| e.into_inner()).add_expected(files);
        }
        if has_images {
            let fallback_files = plain_file_paths(&entries);
            let pending_imgs = pending.clone();
            let keep_imgs = keep.clone();
            let spawned = std::thread::Builder::new()
                .name("rune-drop-write".into())
                .spawn(move || {
                    let leading = materialize_entries(entries);
                    let done = {
                        let mut p = pending_imgs.lock().unwrap_or_else(|e| e.into_inner());
                        p.finish_leading(leading)
                    };
                    if let Some(paths) = done {
                        deliver_on_main(key, token, paths, at, &keep_imgs);
                    }
                });
            if spawned.is_err() {
                let done = {
                    let mut p = pending.lock().unwrap_or_else(|e| e.into_inner());
                    p.finish_leading(fallback_files)
                };
                if let Some(paths) = done {
                    deliver_on_main(key, token, paths, at, &keep);
                }
            }
        }
        let done = pending.lock().unwrap_or_else(|e| e.into_inner()).finish_registering();
        if let Some(paths) = done {
            deliver_on_main(key, token, paths, at, &keep);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "drop_tests.rs"]
mod tests;

#[cfg(test)]
mod promise_receiver_tests {
    use super::*;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source_handled: u8) -> i32;
    }

    static DEALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
    static DEALLOC_ON_MAIN: AtomicBool = AtomicBool::new(false);

    fn make_dealloc_probe() -> Retained<AnyObject> {
        static CLASS: std::sync::OnceLock<&'static AnyClass> = std::sync::OnceLock::new();
        let cls = *CLASS.get_or_init(|| {
            let mut builder = ClassBuilder::new(c"RuneDropDeallocProbe", class!(NSObject))
                .expect("register RuneDropDeallocProbe");
            unsafe extern "C" fn dealloc(this: *mut AnyObject, _cmd: Sel) {
                DEALLOC_ON_MAIN.store(objc2::MainThreadMarker::new().is_some(), Ordering::SeqCst);
                DEALLOC_COUNT.fetch_add(1, Ordering::SeqCst);
                // SAFETY: `[super dealloc]` forwards to `NSObject`'s `-dealloc` at the end of teardown.
                unsafe {
                    let superclass = class!(NSObject);
                    let _: () = objc2::msg_send![super(this, superclass), dealloc];
                }
            }
            // SAFETY: `-dealloc` has signature `v@:` on `NSObject`.
            unsafe {
                builder.add_method(sel!(dealloc), dealloc as unsafe extern "C" fn(_, _));
            }
            builder.register()
        });
        // SAFETY: `+[RuneDropDeallocProbe new]` returns a fresh +1 retained `NSObject` subclass.
        unsafe { msg_send![cls, new] }
    }

    #[test]
    fn expected_promise_files_prefers_file_names_over_multi_uti_file_types() {
        assert_eq!(expected_promise_files(1, 3), 1, "one file advertised under three UTIs expects one callback");
        assert_eq!(expected_promise_files(3, 1), 3, "legacy multi-file single-UTI promise expects three callbacks");
        assert_eq!(expected_promise_files(0, 2), 2, "empty fileNames falls back to fileTypes count");
        assert_eq!(expected_promise_files(0, 0), 1, "empty fileNames and fileTypes still expects at least one");
    }

    #[test]
    fn promise_reader_block_contains_panics_across_objc_block_abi() {
        let pending = Arc::new(Mutex::new(PendingDrop::new(1, Vec::new())));
        let keep = Arc::new(Mutex::new(None));
        let reader = make_promise_reader(
            0xdead,
            1,
            (0.0, 0.0),
            pending.clone(),
            keep,
            |_, _| panic!("reader panic"),
        );
        reader.call((std::ptr::null_mut(), std::ptr::null_mut()));
        assert_eq!(pending.lock().unwrap().finished, 0);
    }

    #[test]
    fn receivers_dropped_off_main_deallocate_on_main_thread() {
        crate::testing::on_main();
    }

    fn receivers_dropped_off_main_deallocate_on_main_thread_on_main(_mtm: objc2::MainThreadMarker) {
        DEALLOC_COUNT.store(0, Ordering::SeqCst);
        DEALLOC_ON_MAIN.store(false, Ordering::SeqCst);

        let receivers = Receivers { _held: vec![make_dealloc_probe()] };
        std::thread::spawn(move || {
            assert!(objc2::MainThreadMarker::new().is_none());
            drop(receivers);
        })
        .join()
        .expect("worker thread");

        assert_eq!(
            DEALLOC_COUNT.load(Ordering::SeqCst),
            0,
            "Receivers dropped on a worker thread must not deallocate AppKit objects there",
        );

        for _ in 0..50 {
            if DEALLOC_COUNT.load(Ordering::SeqCst) >= 1 {
                break;
            }
            // SAFETY: called on the real main thread to drain `_dispatch_main_q`.
            unsafe {
                CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.01, 1);
            }
        }
        assert_eq!(DEALLOC_COUNT.load(Ordering::SeqCst), 1);
        assert!(DEALLOC_ON_MAIN.load(Ordering::SeqCst), "probe must deallocate on the main thread");
    }

    crate::testing::register_main_thread_tests! {
        receivers_dropped_off_main_deallocate_on_main_thread => receivers_dropped_off_main_deallocate_on_main_thread_on_main,
    }
}
