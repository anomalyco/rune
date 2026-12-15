//! Drags from other apps onto a window, on macOS. winit's window takes only file paths, so a
//! drag carrying none was refused: the screenshot thumbnail, Photos and browsers' images send a
//! file promise, Safari and canvases bare image data. The content view becomes the window's
//! drag destination instead (a per-instance subclass, as `own_window_dragging` makes): a file
//! promise is received into a temporary folder and image data is written there as a file, so a
//! drop still reaches `El::on_drop_files` as paths. AppKit says where the drag is at every step,
//! so the host needn't sample the pointer.

#![allow(unsafe_code)]

mod staging;

use std::cell::{Cell, RefCell};
use std::collections::hash_map::Entry;
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
#[cfg(test)]
use objc2_app_kit::NSPasteboardItem;
use objc2_app_kit::{NSPasteboard, NSView};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSPoint, NSString, NSURL};
use rune_core::fx::FxHashMap;

use crate::platform::macos::{has_subclass, kvo_observed};
use crate::window::FileStep;

pub(crate) use staging::file_path;
#[cfg(test)]
use staging::{
    FILE_URL, PLAIN_TEXT, PROMISED_NAME, PROMISED_TYPE, StagedImage, UTF8_TEXT, extension,
    free_name, is_ephemeral_drop_path, url_stem, write_staged_image_with,
};
use staging::{
    Item, PendingDrop, StagedEntry, drop_dir, drop_step, expected_promise_files, has_text_item,
    items, materialize_entries, plain_file_paths, registered_types, spawn_image_drop_with,
    stage_file_item, stage_image, stage_promise_fallback, text_from_pasteboard,
};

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
    /// Each content view's steps since its host last took them, by the view's address (a trusted
    /// internal pointer key, so Fx-hashed).
    static DESTS: RefCell<FxHashMap<usize, Dest>> = RefCell::default();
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
        DESTS.try_with(|d| {
            // One probe: remove only this registration's entry, not a later window's at the same address.
            if let Entry::Occupied(dest) = d.borrow_mut().entry(self.key) && dest.get().token == self.token { dest.remove(); }
        }).ok();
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

fn with_dest_mut(key: usize, token: Option<u64>, f: impl FnOnce(&mut Dest)) {
    DESTS.with(|d| {
        let mut map = d.borrow_mut();
        if let Some(dest) = map.get_mut(&key).filter(|dest| token.is_none_or(|t| dest.token == t)) {
            f(dest);
        }
    });
}

/// Installs the `RuneDrops_` subclass on `view` unless already present. Returns `false` when
/// `view` is already observed with KVO so Rune never places a subclass above KVO's.
unsafe fn subclass_view(view: &AnyObject) -> bool {
    if has_subclass(view, b"RuneDrops_") { return true; }
    // SAFETY: caller guarantees `view` is a live ObjC object on the main thread.
    if unsafe { kvo_observed(view) } { return false; }
    let base = view.class();
    let base_name = base.name().to_bytes();
    let mut bytes = Vec::with_capacity(b"RuneDrops_".len() + base_name.len() + 1);
    bytes.extend_from_slice(b"RuneDrops_");
    bytes.extend_from_slice(base_name);
    let Ok(name) = std::ffi::CString::new(bytes) else { return false };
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
        if !subclass_view(&view) { return None; }
        view.registerForDraggedTypes(&NSArray::from_retained_slice(&registered_types()));
    }
    Some(register(key))
}

/// The steps of drags over `window` since the last call.
pub(crate) fn take(window: &winit::window::Window) -> Vec<FileStep> {
    crate::platform::macos::content_view(window).map_or_else(Vec::new, |v| take_key(Retained::as_ptr(&v) as usize))
}

fn take_key(key: usize) -> Vec<FileStep> {
    DESTS.with(|d| d.borrow_mut().get_mut(&key).map(|d| std::mem::take(&mut d.steps)).unwrap_or_default())
}

/// Syncs the runtime's hovered `DropFeedback` for an active plain-text drag on `window`.
pub(crate) fn set_feedback(window: &winit::window::Window, feedback: Option<&crate::el::DropFeedback>) {
    let (Some(fb), Some(view)) = (feedback, crate::platform::macos::content_view(window)) else { return };
    let accepted = !fb.accepted_operations().is_empty();
    with_dest_mut(Retained::as_ptr(&view) as usize, None, |dest| {
        if dest.over_text { dest.text_accepted = Some(accepted); }
    });
}

fn push_into(dest: &mut Dest, step: FileStep) {
    // A move replaces the move before it: the host wants only the latest position.
    if matches!(step, FileStep::Move(_)) && matches!(dest.steps.last(), Some(FileStep::Move(_))) { dest.steps.pop(); }
    match step {
        FileStep::Enter(..) | FileStep::EnterWith { .. } | FileStep::EnterFilesAndTextWith { .. } => {
            (dest.over, dest.over_text, dest.text_accepted) = (true, false, None);
        }
        FileStep::EnterTextWith { .. } => {
            (dest.over, dest.over_text, dest.text_accepted) = (true, true, None);
        }
        FileStep::Move(_) | FileStep::MoveWith { .. } => dest.over = true,
        FileStep::Drop(..)
        | FileStep::DropWith { .. }
        | FileStep::DropTextWith { .. }
        | FileStep::DropFilesAndTextWith { .. }
        | FileStep::Leave => {
            (dest.over, dest.over_text, dest.text_accepted) = (false, false, None);
        }
    }
    dest.steps.push(step);
}

fn push(key: usize, step: FileStep) { with_dest_mut(key, None, |dest| push_into(dest, step)); }

fn push_for(key: usize, token: u64, step: FileStep) {
    with_dest_mut(key, Some(token), |dest| push_into(dest, step));
}

fn token(key: usize) -> Option<u64> { DESTS.with(|d| d.borrow().get(&key).map(|d| d.token)) }

fn drag_state(key: usize) -> (bool, bool, Option<bool>) {
    DESTS.with(|d| d.borrow().get(&key).map_or((false, false, None), |d| (d.over, d.over_text, d.text_accepted)))
}

fn over(key: usize) -> bool { drag_state(key).0 }

fn clear_over(key: usize) {
    with_dest_mut(key, None, |dest| (dest.over, dest.over_text, dest.text_accepted) = (false, false, None));
}

/// The operation a drag gets: copy, else what the source calls generic, else none (a Rune
/// window's own drag-out offers nothing to the app).
fn operation(mask: usize) -> usize {
    const COPY: usize = 1;
    const GENERIC: usize = 4;
    if mask & COPY != 0 { COPY } else if mask & GENERIC != 0 { GENERIC } else { 0 }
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
            impl MainDrop { fn release(self) { drop(self.0); } }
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

fn finish_pending(
    key: usize, token: u64, at: (f32, f32), pending: &Mutex<PendingDrop>,
    keep: &Mutex<Option<Receivers>>, step: impl FnOnce(&mut PendingDrop) -> Option<Vec<PathBuf>>,
) {
    let done = step(&mut pending.lock().unwrap_or_else(|e| e.into_inner()));
    if let Some(paths) = done { deliver_on_main(key, token, paths, at, keep); }
}

fn spawn_image_drop(key: usize, token: u64, entries: Vec<StagedEntry>, at: (f32, f32)) -> bool {
    spawn_image_drop_with(entries, at, move |step| {
        crate::platform::main_queue::on_main(move || push_for(key, token, step));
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
            let (op, at) = (operation(mask), location(view(this), info));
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
                    at, mods: crate::Mods::default(), allowed: crate::DragOperations::COPY, operation: None,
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

fn make_promise_reader(
    key: usize, token: u64, at: (f32, f32), pending_files: Arc<Mutex<PendingDrop>>,
    keep_files: Arc<Mutex<Option<Receivers>>>,
    extract: impl Fn(*mut NSURL, *mut NSError) -> Option<PathBuf> + 'static,
) -> block2::RcBlock<dyn Fn(*mut NSURL, *mut NSError)> {
    block2::RcBlock::new(move |url: *mut NSURL, error: *mut NSError| {
        contained_named("file promise reader", (), || {
            let path = extract(url, error);
            finish_pending(key, token, at, &pending_files, &keep_files, |p| p.finish_promise(path));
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
            let (at, pb) = (location(view(this), info), pasteboard(info));
            let items = items(&pb);
            let mut entries = Vec::with_capacity(items.len());
            let mut produced = Vec::with_capacity(items.len());
            let (mut has_staged, mut promised) = (false, false);
            for (item, found) in &items {
                let entry = match found {
                    Item::File(path) => stage_file_item(item, path),
                    Item::Image(kind, ext) => stage_image(item, kind, ext).map(StagedEntry::Image),
                    Item::Promise(_) => {
                        promised = true;
                        None
                    }
                };
                produced.push(entry.is_some());
                if let Some(entry) = entry {
                    has_staged |= entry.needs_background_write();
                    entries.push(entry);
                }
            }
            if promised && let Some(tok) = token(key) {
                match receive(key, tok, &pb, entries, has_staged, at) {
                    Ok(()) => { clear_over(key); return Bool::YES; }
                    Err(returned) => {
                        let mut kept = returned.into_iter();
                        let mut rebuilt = Vec::with_capacity(items.len());
                        has_staged = false;
                        for ((item, found), had_entry) in items.iter().zip(produced) {
                            let entry = if had_entry {
                                kept.next()
                            } else if matches!(found, Item::Promise(_)) {
                                stage_promise_fallback(item)
                            } else {
                                None
                            };
                            if let Some(entry) = entry {
                                has_staged |= entry.needs_background_write();
                                rebuilt.push(entry);
                            }
                        }
                        entries = rebuilt;
                    }
                }
            }
            if has_staged {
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
                        text, at, mods: crate::Mods::default(),
                        allowed: crate::DragOperations::COPY, operation: Some(crate::DragOperation::Copy),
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
    key: usize, token: u64, pb: &NSPasteboard, entries: Vec<StagedEntry>, has_staged: bool, at: (f32, f32),
) -> Result<(), Vec<StagedEntry>> {
    // SAFETY: called on the main thread with a live `NSPasteboard`; Objective-C selectors match
    // `NSPasteboard`/`NSFilePromiseReceiver`/`NSOperationQueue`, `keep` retains every receiver
    // until the drop lands (where AppKit passes a live `NSURL` when `error` is null), and
    // `deliver_on_main` hops back to the main queue before touching thread-local state.
    unsafe {
        let Some(class) = AnyClass::get(c"NSFilePromiseReceiver") else { return Err(entries) };
        let Some(class) = Retained::<AnyObject>::retain(class as *const AnyClass as *mut AnyObject) else { return Err(entries) };
        let classes = NSArray::from_retained_slice(&[class]);
        let opts = NSDictionary::<NSString, AnyObject>::new();
        let Some(receivers): Option<Retained<NSArray<AnyObject>>> = msg_send![pb, readObjectsForClasses: &*classes, options: &*opts]
        else { return Err(entries) };
        let receivers = receivers.to_vec();
        if receivers.is_empty() { return Err(entries); }
        let Some(dir) = drop_dir() else { return Err(entries) };
        // The sources write off the main thread; staged images run on their own worker; the drop
        // is queued back on the main queue once every piece has finished, and not before every
        // receiver has been asked (a fast source can answer while the next is still being asked).
        let queue: Retained<AnyObject> = msg_send![class!(NSOperationQueue), new];
        let leading = if has_staged { Vec::new() } else { plain_file_paths(&entries) };
        let pending = Arc::new(Mutex::new(PendingDrop::registering(leading)));
        pending.lock().unwrap_or_else(|e| e.into_inner()).add_expected(usize::from(has_staged));
        // The receivers live until the drop lands, and go on the main thread.
        let keep = Arc::new(Mutex::new(Some(Receivers { _held: receivers.clone() })));
        let destination = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(&dir.to_string_lossy()), true);
        for receiver in &receivers {
            let reader = make_promise_reader(key, token, at, pending.clone(), keep.clone(), |url, error| {
                error.is_null().then(|| url.as_ref()?.path()).flatten().map(|p| PathBuf::from(p.to_string()))
            });
            let _: () = msg_send![receiver, receivePromisedFilesAtDestination: &*destination, options: &*opts,
                operationQueue: &*queue, reader: &*reader];
            // `fileNames` is populated once `receivePromisedFilesAtDestination:` is called and
            // matches the actual promised files even when `fileTypes` advertises multiple UTIs.
            let types: Option<Retained<NSArray<NSString>>> = msg_send![receiver, fileTypes];
            let names: Option<Retained<NSArray<NSString>>> = msg_send![receiver, fileNames];
            let files = expected_promise_files(names.map_or(0, |n| n.count()), types.map_or(0, |t| t.count()));
            pending.lock().unwrap_or_else(|e| e.into_inner()).add_expected(files);
        }
        if has_staged {
            let fallback_files = plain_file_paths(&entries);
            let (pending_imgs, keep_imgs) = (pending.clone(), keep.clone());
            let spawned = std::thread::Builder::new().name("rune-drop-write".into()).spawn(move || {
                let leading = materialize_entries(entries);
                finish_pending(key, token, at, &pending_imgs, &keep_imgs, |p| p.finish_leading(leading));
            });
            if spawned.is_err() {
                finish_pending(key, token, at, &pending, &keep, |p| p.finish_leading(fallback_files));
            }
        }
        finish_pending(key, token, at, &pending, &keep, PendingDrop::finish_registering);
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
        let reader = make_promise_reader(0xdead, 1, (0.0, 0.0), pending.clone(), keep, |_, _| panic!("reader panic"));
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
            if DEALLOC_COUNT.load(Ordering::SeqCst) >= 1 { break; }
            // SAFETY: called on the real main thread to drain `_dispatch_main_q`.
            unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.01, 1); }
        }
        assert_eq!(DEALLOC_COUNT.load(Ordering::SeqCst), 1);
        assert!(DEALLOC_ON_MAIN.load(Ordering::SeqCst), "probe must deallocate on the main thread");
    }

    crate::testing::register_main_thread_tests! {
        receivers_dropped_off_main_deallocate_on_main_thread => receivers_dropped_off_main_deallocate_on_main_thread_on_main,
    }
}