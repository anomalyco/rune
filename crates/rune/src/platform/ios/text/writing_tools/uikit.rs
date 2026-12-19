//! Runtime-probed `UIWritingToolsCoordinator` (iOS 18.2+) interaction and delegate bridge.
//!
//! Uses only public UIKit classes, protocols, and selectors looked up at runtime via
//! `lookup_class`, `lookup_protocol`, and `respondsToSelector:` so builds targeting iOS 15.0+
//! compile and run cleanly without crashing on iOS 15.0–18.1.

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Arc, OnceLock};

use rune_objc::foundation::{NSArray, NSAttributedString, NSMutableArray, NSValue};
use rune_objc::{
    AnyObject, BOOL, Block, CGFloat, CGPoint, CGRect, CGSize, Class, NSRange, NSString, Retained,
    Sel, class, from_objc_bool, lookup_class, msg_send, sel,
};

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::host::objc::{
    add_boxed_ivars_slot, add_method, alloc_init_with_ivars, dealloc_boxed_ivars, downcast_ref,
    lookup_protocol, read_boxed_ivars, read_nsstring_opt, responds_to, rune_subclass,
};
use crate::platform::ios::text::doc::DocKind;
use crate::platform::ios::text::geometry::{SelectionRect, sanitize_caret_rect};
use crate::platform::ios::text::session::SessionId;
use crate::platform::ios::text::traits::TextTraits;
use crate::platform::ios::view::{mutate_text_session, query_text_session};

use super::{
    ContextStamp, apply_coordinator_replacement, apply_coordinator_selection,
    map_context_range_to_doc, plan_context_range, should_clear_context_for_state,
    underline_segment,
};

type ArrayCompletion = Block<dyn Fn(*mut AnyObject)>;
type ReplaceCompletion = Block<dyn Fn(*mut AnyObject)>;
type PreviewCompletion = Block<dyn Fn(*mut AnyObject)>;
type VoidCompletion = Block<dyn Fn()>;

struct ActiveContext {
    id: String,
    stamp: ContextStamp,
}

struct DelegateState {
    slot: Arc<WakeSlot>,
    session_id: SessionId,
    retired: Cell<bool>,
    active_context: RefCell<Option<ActiveContext>>,
}

impl DelegateState {
    fn upgrade_live(&self) -> Option<(Retained<AnyObject>, SessionId)> {
        if self.retired.get() {
            return None;
        }
        Some((self.slot.upgrade()?, self.session_id))
    }
}

fn delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneWritingToolsDelegate", c"NSObject", |builder| {
        if let Some(proto) = lookup_protocol(c"UIWritingToolsCoordinatorDelegate") {
            let _ = builder.add_protocol(proto);
        }
        add_boxed_ivars_slot(builder);
        // SAFETY: all selector type encodings and Rust function signatures match UIKit's public
        // `UIWritingToolsCoordinatorDelegate` protocol (iOS 18.2+) and `NSObject.dealloc` ABI.
        unsafe {
            add_method!(
                builder,
                sel!(writingToolsCoordinator:requestsContextsForScope:completion:),
                c"v@:@q@?",
                wt_requests_contexts => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, isize, *mut ArrayCompletion)
            );
            add_method!(
                builder,
                sel!(writingToolsCoordinator:replaceRange:inContext:proposedText:reason:animationParameters:completion:),
                c"v@:@{_NSRange=QQ}@@q@@?",
                wt_replace_range => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, NSRange, *mut AnyObject, *mut AnyObject, isize, *mut AnyObject, *mut ReplaceCompletion)
            );
            add_method!(
                builder,
                sel!(writingToolsCoordinator:selectRanges:inContext:completion:),
                c"v@:@@@@?",
                wt_select_ranges => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject, *mut VoidCompletion)
            );
            add_method!(
                builder,
                sel!(writingToolsCoordinator:requestsBoundingBezierPathsForRange:inContext:completion:),
                c"v@:@{_NSRange=QQ}@@?",
                wt_bounding_paths => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, NSRange, *mut AnyObject, *mut ArrayCompletion)
            );
            add_method!(
                builder,
                sel!(writingToolsCoordinator:requestsUnderlinePathsForRange:inContext:completion:),
                c"v@:@{_NSRange=QQ}@@?",
                wt_underline_paths => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, NSRange, *mut AnyObject, *mut ArrayCompletion)
            );
            add_method!(
                builder,
                sel!(writingToolsCoordinator:prepareForTextAnimation:forRange:inContext:completion:),
                c"v@:@q{_NSRange=QQ}@@?",
                wt_prepare_animation => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, isize, NSRange, *mut AnyObject, *mut VoidCompletion)
            );
            add_method!(
                builder,
                sel!(writingToolsCoordinator:requestsPreviewForTextAnimation:ofRange:inContext:completion:),
                c"v@:@q{_NSRange=QQ}@@?",
                wt_request_preview => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, isize, NSRange, *mut AnyObject, *mut PreviewCompletion)
            );
            add_method!(
                builder,
                sel!(writingToolsCoordinator:finishTextAnimation:forRange:inContext:completion:),
                c"v@:@q{_NSRange=QQ}@@?",
                wt_finish_animation => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, isize, NSRange, *mut AnyObject, *mut VoidCompletion)
            );
            add_method!(
                builder,
                sel!(writingToolsCoordinator:willChangeToState:completion:),
                c"v@:@q@?",
                wt_will_change_state => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, isize, *mut VoidCompletion)
            );
            add_method!(
                builder,
                sel!(dealloc),
                c"v@:",
                dealloc_boxed_ivars::<DelegateState> => unsafe extern "C-unwind" fn(*mut AnyObject, Sel)
            );
        }
    })
}

unsafe fn call_void(completion: *mut VoidCompletion) {
    // SAFETY: caller guarantees `completion` is null or a live `void (^)(void)` block.
    if let Some(block) = unsafe { completion.as_ref() } {
        block.call(());
    }
}

unsafe fn call_obj(completion: *mut Block<dyn Fn(*mut AnyObject)>, arg: *mut AnyObject) {
    // SAFETY: caller guarantees `completion` is null or a live `void (^)(id)` block.
    if let Some(block) = unsafe { completion.as_ref() } {
        block.call((arg,));
    }
}

unsafe fn empty_ns_array() -> Retained<NSArray> {
    // SAFETY: an empty slice contains no null pointers.
    unsafe { NSArray::from_ptrs(&[]) }
}

/// Reads `context.identifier.UUIDString` as an owned UTF-8 string.
unsafe fn read_context_id(context: *mut AnyObject) -> Option<String> {
    if context.is_null() {
        return None;
    }
    // SAFETY: guarded selector check on a live `UIWritingToolsCoordinatorContext *`.
    if !unsafe { responds_to(context, sel!(identifier)) } {
        return None;
    }
    // SAFETY: `identifier` returns a `+0` `NSUUID *` on the main thread.
    let uuid: *mut AnyObject = unsafe { msg_send![context, identifier] };
    if uuid.is_null() {
        return None;
    }
    // SAFETY: guarded selector check on a live `NSUUID *`.
    if !unsafe { responds_to(uuid, sel!(UUIDString)) } {
        return None;
    }
    // SAFETY: `UUIDString` returns a `+0` `NSString *`.
    let ns_str: *mut AnyObject = unsafe { msg_send![uuid, UUIDString] };
    // SAFETY: `ns_str` is null or a live `NSString *`.
    unsafe { read_nsstring_opt(ns_str) }
}

fn clear_active_context(state: &DelegateState) {
    if let Ok(mut slot) = state.active_context.try_borrow_mut() {
        *slot = None;
    }
}

unsafe fn verify_context_session(
    view: &Retained<AnyObject>,
    sid: SessionId,
    stamp: ContextStamp,
) -> bool {
    // SAFETY: caller guarantees `view` is a strongly retained live `RuneView` on the main thread.
    unsafe {
        query_text_session(view, sid, |s| {
            !s.traits.secure_text_entry
                && s.traits.writing_tools_enabled()
                && s.doc.kind() == DocKind::PlainField
                && ContextStamp::of(&s.doc) == stamp
        })
        .unwrap_or(false)
    }
}

/// Returns the cached `(uuid, stamp)` iff `state` is active and `context`'s UUID matches.
unsafe fn matching_context(
    state: &DelegateState,
    context: *mut AnyObject,
) -> Option<(String, ContextStamp)> {
    // SAFETY: caller guarantees `context` is null or a live `UIWritingToolsCoordinatorContext *`.
    let id = unsafe { read_context_id(context) }?;
    let guard = state.active_context.try_borrow().ok()?;
    guard
        .as_ref()
        .filter(|ctx| ctx.id == id)
        .map(|ctx| (ctx.id.clone(), ctx.stamp))
}

unsafe fn class_responds(cls: &Class, selector: Sel) -> bool {
    // SAFETY: `cls` is a live Objective-C class descriptor.
    let ok: BOOL = unsafe { msg_send![cls, respondsToSelector: selector] };
    from_objc_bool(ok)
}

unsafe fn instances_respond(cls: &Class, selector: Sel) -> bool {
    // SAFETY: `cls` is a live Objective-C class descriptor.
    let ok: BOOL = unsafe { msg_send![cls, instancesRespondToSelector: selector] };
    from_objc_bool(ok)
}

unsafe fn build_bezier_paths(rects: &[SelectionRect], underline: bool) -> Retained<NSMutableArray> {
    let arr = NSMutableArray::with_capacity(rects.len());
    let Some(path_cls) = lookup_class(c"UIBezierPath") else {
        return arr;
    };
    if underline {
        // SAFETY: checking `+bezierPath` on verified `UIBezierPath`.
        if !unsafe { class_responds(path_cls, sel!(bezierPath)) } {
            return arr;
        }
        for sr in rects {
            let (p0, p1) = underline_segment(sr.rect);
            // SAFETY: `+bezierPath` returns a `+0` autoreleased `UIBezierPath *`.
            let raw: *mut AnyObject = unsafe { msg_send![path_cls, bezierPath] };
            // SAFETY: retains the returned `UIBezierPath` if non-null.
            let Some(path) = (unsafe { Retained::retain_raw(raw) }) else {
                continue;
            };
            // SAFETY: `moveToPoint:` and `addLineToPoint:` are standard `UIBezierPath` methods.
            unsafe {
                let (): () = msg_send![&*path, moveToPoint: CGPoint { x: p0[0] as CGFloat, y: p0[1] as CGFloat }];
                let (): () = msg_send![&*path, addLineToPoint: CGPoint { x: p1[0] as CGFloat, y: p1[1] as CGFloat }];
            }
            arr.add_object(&path);
        }
    } else {
        // SAFETY: checking `+bezierPathWithRect:` on verified `UIBezierPath`.
        if !unsafe { class_responds(path_cls, sel!(bezierPathWithRect:)) } {
            return arr;
        }
        for sr in rects {
            let r = sanitize_caret_rect(sr.rect);
            let cg = CGRect {
                origin: CGPoint { x: r[0] as CGFloat, y: r[1] as CGFloat },
                size: CGSize { width: r[2] as CGFloat, height: r[3] as CGFloat },
            };
            // SAFETY: `+bezierPathWithRect:` returns a `+0` autoreleased `UIBezierPath *`.
            let raw: *mut AnyObject = unsafe { msg_send![path_cls, bezierPathWithRect: cg] };
            // SAFETY: retains the returned `UIBezierPath` if non-null.
            if let Some(path) = unsafe { Retained::retain_raw(raw) } {
                arr.add_object(&path);
            }
        }
    }
    arr
}

extern "C-unwind" fn wt_requests_contexts(
    this: *mut AnyObject,
    _cmd: Sel,
    _coord: *mut AnyObject,
    scope: isize,
    completion: *mut ArrayCompletion,
) {
    let result = catch_unwind(AssertUnwindSafe(|| -> Option<Retained<NSArray>> {
        // SAFETY: `this` is a live `RuneWritingToolsDelegate` on UIKit's main thread.
        let state = unsafe { read_boxed_ivars::<DelegateState>(this) }?;
        let (view, sid) = state.upgrade_live()?;
        let ctx_cls = lookup_class(c"UIWritingToolsCoordinatorContext")?;
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        let snap = unsafe {
            query_text_session(&view, sid, |s| {
                if s.traits.secure_text_entry
                    || !s.traits.writing_tools_enabled()
                    || s.doc.kind() != DocKind::PlainField
                {
                    return None;
                }
                Some((
                    s.doc.text().to_owned(),
                    ContextStamp::of(&s.doc),
                    s.doc.utf16_len(),
                    s.doc.selected_range_utf16(),
                ))
            })
            .flatten()
        };
        let Some((text, stamp, utf16_len, selection)) = snap else {
            clear_active_context(state);
            return None;
        };
        let (loc, len) = plan_context_range(scope, utf16_len, selection);
        let ns_text = NSString::from_str(&text);
        let attr = NSAttributedString::from_nsstring(&ns_text);
        // SAFETY: verify initializer before calling `+alloc` so an unsupported class never leaks.
        if !unsafe { instances_respond(ctx_cls, sel!(initWithAttributedString:range:)) } {
            return None;
        }
        // SAFETY: `alloc` + `initWithAttributedString:range:` returns a `+1` context or nil.
        let ctx = unsafe {
            let alloc: *mut AnyObject = msg_send![ctx_cls, alloc];
            if alloc.is_null() {
                return None;
            }
            let raw: *mut AnyObject = msg_send![
                alloc,
                initWithAttributedString: attr.as_objc_ptr(),
                range: NSRange::new(loc, len)
            ];
            Retained::from_retained(raw)?
        };
        // SAFETY: `ctx` is a live `UIWritingToolsCoordinatorContext`.
        let id = unsafe { read_context_id(ctx.as_ptr()) }?;
        if let Ok(mut slot) = state.active_context.try_borrow_mut() {
            *slot = Some(ActiveContext { id, stamp });
        } else {
            return None;
        }
        let ptrs = [ctx.as_ptr().cast_const()];
        // SAFETY: `ctx` is a live, non-null `UIWritingToolsCoordinatorContext`.
        Some(unsafe { NSArray::from_ptrs(&ptrs) })
    }));
    // SAFETY: always invoke UIKit's completion block on the main thread with a valid `NSArray`.
    unsafe {
        match result {
            Ok(Some(arr)) => call_obj(completion, arr.as_objc_ptr()),
            _ => {
                let empty = empty_ns_array();
                call_obj(completion, empty.as_objc_ptr());
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
extern "C-unwind" fn wt_replace_range(
    this: *mut AnyObject,
    _cmd: Sel,
    _coord: *mut AnyObject,
    range: NSRange,
    context: *mut AnyObject,
    proposed_text: *mut AnyObject,
    _reason: isize,
    _animation_parameters: *mut AnyObject,
    completion: *mut ReplaceCompletion,
) {
    let result = catch_unwind(AssertUnwindSafe(|| -> Option<Retained<NSAttributedString>> {
        if proposed_text.is_null() {
            return None;
        }
        // SAFETY: `this` is a live `RuneWritingToolsDelegate` on UIKit's main thread.
        let state = unsafe { read_boxed_ivars::<DelegateState>(this) }?;
        let (view, sid) = state.upgrade_live()?;
        // SAFETY: `context` is null or a live `UIWritingToolsCoordinatorContext *`.
        let (ctx_id, stamp) = unsafe { matching_context(state, context) }?;
        // SAFETY: guarded selector check on live `NSAttributedString *`.
        if !unsafe { responds_to(proposed_text, sel!(string)) } {
            return None;
        }
        // SAFETY: `-[NSAttributedString string]` returns a `+0` `NSString *`.
        let ns_str: *mut AnyObject = unsafe { msg_send![proposed_text, string] };
        // SAFETY: `ns_str` is null or a live `NSString *`.
        let replacement = unsafe { read_nsstring_opt(ns_str) }?;
        // SAFETY: verify policy and context revision immediately before mutating (no ObjC calls between).
        if !unsafe { verify_context_session(&view, sid, stamp) } {
            clear_active_context(state);
            return None;
        }
        let mut applied = false;
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread; no borrows held.
        unsafe {
            mutate_text_session(&view, sid, |doc| {
                if let Some(edits) = apply_coordinator_replacement(
                    doc,
                    range.location,
                    range.length,
                    stamp,
                    &replacement,
                ) {
                    applied = true;
                    let next_stamp = ContextStamp::of(doc);
                    if let Ok(mut slot) = state.active_context.try_borrow_mut()
                        && let Some(ctx) = slot.as_mut()
                        && ctx.id == ctx_id
                        && ctx.stamp == stamp
                    {
                        ctx.stamp = next_stamp;
                    }
                    edits
                } else {
                    Vec::new()
                }
            });
        }
        if !applied {
            return None;
        }
        Some(NSAttributedString::from_nsstring(&NSString::from_str(&replacement)))
    }));
    // SAFETY: always invoke UIKit's completion block; pass `nil` on rejection or panic.
    unsafe {
        match result {
            Ok(Some(applied)) => call_obj(completion, applied.as_objc_ptr()),
            _ => call_obj(completion, ptr::null_mut()),
        }
    }
}

extern "C-unwind" fn wt_select_ranges(
    this: *mut AnyObject,
    _cmd: Sel,
    _coord: *mut AnyObject,
    ranges: *mut AnyObject,
    context: *mut AnyObject,
    completion: *mut VoidCompletion,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `RuneWritingToolsDelegate` on UIKit's main thread.
        let Some(state) = (unsafe { read_boxed_ivars::<DelegateState>(this) }) else {
            return;
        };
        let Some((view, sid)) = state.upgrade_live() else {
            return;
        };
        // SAFETY: `context` is null or a live `UIWritingToolsCoordinatorContext *`.
        let Some((_, stamp)) = (unsafe { matching_context(state, context) }) else {
            return;
        };
        // SAFETY: `ranges` is null or UIKit's `NSArray<NSValue *> *` on the main thread.
        let first_range = unsafe {
            ranges
                .as_ref()
                .and_then(|o| downcast_ref::<NSArray>(o, class!(NSArray)))
                .and_then(|arr| arr.object_at_index(0))
                .and_then(|v| downcast_ref::<NSValue>(&v, class!(NSValue)).and_then(NSValue::get_range))
        };
        let Some(r) = first_range else {
            return;
        };
        // SAFETY: verify policy and context revision immediately before mutating.
        if !unsafe { verify_context_session(&view, sid, stamp) } {
            clear_active_context(state);
            return;
        }
        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
        unsafe {
            mutate_text_session(&view, sid, |doc| {
                apply_coordinator_selection(doc, r.location, r.length, stamp)
                    .unwrap_or_default()
            });
        }
    }));
    // SAFETY: always invoke UIKit's completion block on the main thread.
    unsafe { call_void(completion) };
}

fn query_paths(
    this: *mut AnyObject,
    range: NSRange,
    context: *mut AnyObject,
    underline: bool,
) -> Option<Retained<NSMutableArray>> {
    // SAFETY: `this` is a live `RuneWritingToolsDelegate` on UIKit's main thread.
    let state = unsafe { read_boxed_ivars::<DelegateState>(this) }?;
    let (view, sid) = state.upgrade_live()?;
    // SAFETY: `context` is null or a live `UIWritingToolsCoordinatorContext *`.
    let (_, stamp) = unsafe { matching_context(state, context) }?;
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    let rects = unsafe {
        query_text_session(&view, sid, |s| {
            if s.traits.secure_text_entry
                || !s.traits.writing_tools_enabled()
                || s.doc.kind() != DocKind::PlainField
            {
                return Vec::new();
            }
            let Some((start, end)) = map_context_range_to_doc(
                range.location,
                range.length,
                stamp,
                ContextStamp::of(&s.doc),
                s.doc.text(),
            ) else {
                return Vec::new();
            };
            s.selection_rects_for_range(start, end)
        })
    }
    .unwrap_or_default();
    // SAFETY: main-thread `UIBezierPath` construction.
    Some(unsafe { build_bezier_paths(&rects, underline) })
}

extern "C-unwind" fn wt_bounding_paths(
    this: *mut AnyObject,
    _cmd: Sel,
    _coord: *mut AnyObject,
    range: NSRange,
    context: *mut AnyObject,
    completion: *mut ArrayCompletion,
) {
    let result = catch_unwind(AssertUnwindSafe(|| query_paths(this, range, context, false)));
    // SAFETY: always invoke UIKit's completion block with a non-null `NSArray`.
    unsafe {
        match result {
            Ok(Some(arr)) => call_obj(completion, arr.as_objc_ptr()),
            _ => {
                let empty = empty_ns_array();
                call_obj(completion, empty.as_objc_ptr());
            }
        }
    }
}

extern "C-unwind" fn wt_underline_paths(
    this: *mut AnyObject,
    _cmd: Sel,
    _coord: *mut AnyObject,
    range: NSRange,
    context: *mut AnyObject,
    completion: *mut ArrayCompletion,
) {
    let result = catch_unwind(AssertUnwindSafe(|| query_paths(this, range, context, true)));
    // SAFETY: always invoke UIKit's completion block with a non-null `NSArray`.
    unsafe {
        match result {
            Ok(Some(arr)) => call_obj(completion, arr.as_objc_ptr()),
            _ => {
                let empty = empty_ns_array();
                call_obj(completion, empty.as_objc_ptr());
            }
        }
    }
}

extern "C-unwind" fn wt_prepare_animation(
    _this: *mut AnyObject,
    _cmd: Sel,
    _coord: *mut AnyObject,
    _text_animation: isize,
    _range: NSRange,
    _context: *mut AnyObject,
    completion: *mut VoidCompletion,
) {
    // SAFETY: UIKit requires invoking the completion block synchronously or asynchronously.
    unsafe { call_void(completion) };
}

extern "C-unwind" fn wt_request_preview(
    _this: *mut AnyObject,
    _cmd: Sel,
    _coord: *mut AnyObject,
    _text_animation: isize,
    _range: NSRange,
    _context: *mut AnyObject,
    completion: *mut PreviewCompletion,
) {
    // `RuneView` renders text directly into its Metal layer without per-range `UIView` snapshots;
    // `UIWritingToolsCoordinatorDelegate` declares this completion argument `_Nullable`.
    // SAFETY: always invoke UIKit's completion block on the main thread.
    unsafe { call_obj(completion, ptr::null_mut()) };
}

extern "C-unwind" fn wt_finish_animation(
    _this: *mut AnyObject,
    _cmd: Sel,
    _coord: *mut AnyObject,
    _text_animation: isize,
    _range: NSRange,
    _context: *mut AnyObject,
    completion: *mut VoidCompletion,
) {
    // SAFETY: UIKit requires invoking the completion block.
    unsafe { call_void(completion) };
}

extern "C-unwind" fn wt_will_change_state(
    this: *mut AnyObject,
    _cmd: Sel,
    _coord: *mut AnyObject,
    new_state: isize,
    completion: *mut VoidCompletion,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `RuneWritingToolsDelegate` on UIKit's main thread.
        if let Some(state) = unsafe { read_boxed_ivars::<DelegateState>(this) }
            && should_clear_context_for_state(new_state)
        {
            clear_active_context(state);
        }
    }));
    // SAFETY: always invoke UIKit's completion block on the main thread.
    unsafe { call_void(completion) };
}

/// Owns the attached `UIWritingToolsCoordinator` (iOS 18.2+) and its delegate for one active
/// `RuneTextInput` session, outside `cell.inner` so delegate callbacks never double-borrow.
pub(in crate::platform::ios::text) struct WritingToolsCoordinatorHost {
    coordinator: Retained<AnyObject>,
    delegate: Retained<AnyObject>,
}

impl WritingToolsCoordinatorHost {
    /// Probes for `UIWritingToolsCoordinator` at runtime (iOS 18.2+), attaches it to `responder`,
    /// and points its effect/decoration container views at `container_view` (`RuneView`).
    ///
    /// Returns `None` on iOS 15.0–18.1 or when `traits.writing_tools_enabled()` is `false`.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread with live `responder` and `container_view` `UIView`s
    /// and no `cell.inner` or `text_host` borrow held.
    pub(in crate::platform::ios::text) unsafe fn attach(
        responder: &AnyObject,
        container_view: &AnyObject,
        slot: Arc<WakeSlot>,
        session_id: SessionId,
        traits: TextTraits,
    ) -> Option<Self> {
        if !traits.writing_tools_enabled() {
            return None;
        }
        let coord_cls = lookup_class(c"UIWritingToolsCoordinator")?;
        let _ctx_cls = lookup_class(c"UIWritingToolsCoordinatorContext")?;
        // SAFETY: `delegate_class()` registers `IVARS_SLOT` and `dealloc_boxed_ivars`.
        let delegate = unsafe {
            alloc_init_with_ivars(
                delegate_class(),
                DelegateState {
                    slot,
                    session_id,
                    retired: Cell::new(false),
                    active_context: RefCell::new(None),
                },
            )?
        };
        // SAFETY: verify initializer before calling `+alloc` so an unsupported class never leaks.
        if !unsafe { instances_respond(coord_cls, sel!(initWithDelegate:)) } {
            return None;
        }
        // SAFETY: `alloc` + `initWithDelegate:` returns a `+1` coordinator or nil.
        let coordinator = unsafe {
            let alloc: *mut AnyObject = msg_send![coord_cls, alloc];
            if alloc.is_null() {
                return None;
            }
            let raw: *mut AnyObject = msg_send![alloc, initWithDelegate: delegate.as_ptr()];
            Retained::from_retained(raw)?
        };
        // SAFETY: guarded selector checks on live `UIWritingToolsCoordinator` and `UIView`.
        unsafe {
            if responds_to(coordinator.as_ptr(), sel!(setEffectContainerView:)) {
                let (): () =
                    msg_send![&*coordinator, setEffectContainerView: ptr::from_ref(container_view)];
            }
            if responds_to(coordinator.as_ptr(), sel!(setDecorationContainerView:)) {
                let (): () = msg_send![
                    &*coordinator,
                    setDecorationContainerView: ptr::from_ref(container_view)
                ];
            }
        }
        let host = Self { coordinator, delegate };
        // SAFETY: `host` holds a freshly initialized live `UIWritingToolsCoordinator`.
        unsafe { host.update_traits(traits) };
        // SAFETY: guarded `addInteraction:` on live `responder` `UIView`.
        unsafe {
            if responds_to(ptr::from_ref(responder), sel!(addInteraction:)) {
                let (): () = msg_send![responder, addInteraction: host.coordinator.as_ptr()];
            } else {
                return None;
            }
        }
        Some(host)
    }

    /// Updates `preferredBehavior` and `preferredResultOptions` in place.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread.
    pub(in crate::platform::ios::text) unsafe fn update_traits(&self, traits: TextTraits) {
        // SAFETY: guarded selector checks on the retained `UIWritingToolsCoordinator`.
        unsafe {
            if responds_to(self.coordinator.as_ptr(), sel!(setPreferredBehavior:)) {
                let (): () = msg_send![
                    &*self.coordinator,
                    setPreferredBehavior: traits.writing_tools_behavior
                ];
            }
            if responds_to(self.coordinator.as_ptr(), sel!(setPreferredResultOptions:)) {
                let (): () = msg_send![
                    &*self.coordinator,
                    setPreferredResultOptions: traits.allowed_writing_tools_result_options
                ];
            }
        }
    }

    /// Marks the delegate retired, drops any cached context, and stops an active Writing Tools
    /// session before removing the interaction from `responder`.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread with the live `responder` to which this coordinator
    /// was attached.
    pub(in crate::platform::ios::text) unsafe fn detach(&mut self, responder: &AnyObject) {
        // SAFETY: retires delegate and stops any in-flight session on the main thread.
        unsafe { self.retire_and_stop() };
        // SAFETY: guarded `removeInteraction:` on live `responder` `UIView`.
        unsafe {
            if responds_to(ptr::from_ref(responder), sel!(removeInteraction:)) {
                let (): () = msg_send![responder, removeInteraction: self.coordinator.as_ptr()];
            }
        }
    }

    /// Returns `true` when a cached context's revision differs from `current_revision` (or when
    /// `current_revision` is `None`). Pure Rust; sends no Objective-C messages.
    pub(in crate::platform::ios::text) unsafe fn is_context_stale(
        &self,
        current_revision: Option<u64>,
    ) -> bool {
        // SAFETY: caller guarantees main thread.
        unsafe { self.check_or_clear_stale(current_revision, false) }
    }

    /// Clears any stale cached context and stops Writing Tools so UIKit does not keep targeting
    /// outdated offsets after an external text change.
    pub(in crate::platform::ios::text) unsafe fn invalidate_if_stale(
        &self,
        current_revision: Option<u64>,
    ) {
        // SAFETY: caller guarantees main thread with no `cell.inner` or `text_host` borrow held.
        if unsafe { self.check_or_clear_stale(current_revision, true) } {
            // SAFETY: main thread with no borrows held.
            unsafe { self.stop_if_supported() };
        }
    }

    unsafe fn check_or_clear_stale(&self, current_revision: Option<u64>, clear: bool) -> bool {
        // SAFETY: `self.delegate` is a live `RuneWritingToolsDelegate` on the main thread.
        let Some(state) = (unsafe { read_boxed_ivars::<DelegateState>(self.delegate.as_ptr()) })
        else {
            return false;
        };
        let Ok(mut slot) = state.active_context.try_borrow_mut() else {
            return false;
        };
        let stale = slot
            .as_ref()
            .is_some_and(|ctx| current_revision != Some(ctx.stamp.text_revision));
        if stale && clear {
            *slot = None;
        }
        stale
    }

    /// Marks the delegate retired and stops any in-flight Writing Tools session when the owning
    /// responder is no longer available.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread.
    pub(in crate::platform::ios::text) unsafe fn retire_and_stop(&mut self) {
        // SAFETY: `self.delegate` is a live `RuneWritingToolsDelegate` on the main thread.
        if let Some(state) = unsafe { read_boxed_ivars::<DelegateState>(self.delegate.as_ptr()) } {
            state.retired.set(true);
            clear_active_context(state);
        }
        // SAFETY: main thread with retained coordinator.
        unsafe { self.stop_if_supported() };
    }

    unsafe fn stop_if_supported(&self) {
        // SAFETY: guarded `stopWritingTools` on the retained `UIWritingToolsCoordinator`.
        unsafe {
            if responds_to(self.coordinator.as_ptr(), sel!(stopWritingTools)) {
                let (): () = msg_send![&*self.coordinator, stopWritingTools];
            }
        }
    }
}
