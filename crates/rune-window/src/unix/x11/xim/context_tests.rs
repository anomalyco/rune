use std::ffi::{CString, c_void};
use std::ptr;
use std::sync::mpsc::{self, TryRecvError};

use rune_core::FxHashMap;

use super::ffi::{XIMPreeditDrawCallbackStruct, XIMText, XPointer};
use super::{
    ImeContext, ImeEvent, OwnedClientData, PreeditClientData, preedit_done_cb, preedit_draw_cb,
    preedit_start_cb,
};

fn fake_ic(id: usize) -> *mut c_void {
    ptr::without_provenance_mut(id)
}

#[test]
fn owned_client_data_keeps_niche_size() {
    assert_eq!(
        std::mem::size_of::<Option<OwnedClientData>>(),
        std::mem::size_of::<*mut PreeditClientData>()
    );
}

#[test]
fn preedit_client_data_survives_moves_rehash_borrows_and_destroy_callback() {
    let (tx, rx) = mpsc::channel();
    let mut registered_ptr: XPointer = ptr::null_mut();

    let ctx = ImeContext::new_with(
        42,
        true,
        true,
        tx,
        |client_ptr| {
            registered_ptr = client_ptr;
            fake_ic(0x1000)
        },
        |_| unreachable!("preedit creation succeeded"),
    )
    .expect("preedit context");
    assert!(!registered_ptr.is_null());
    assert!(ctx.has_preedit_style());
    assert!(ctx.is_allowed());

    // Move `ImeContext` into an `FxHashMap` and trigger multiple rehashes so the struct moves in
    // memory without invalidating `registered_ptr`.
    let mut contexts: FxHashMap<u32, Option<ImeContext>> = FxHashMap::default();
    contexts.insert(42, Some(ctx));
    for win in 100..228 {
        let (dummy_tx, _) = mpsc::channel();
        let dummy = ImeContext::new_with(
            win,
            false,
            false,
            dummy_tx,
            |_| unreachable!("non-preedit"),
            |is_fallback| {
                assert!(!is_fallback);
                fake_ic(0x2000 + win as usize)
            },
        );
        contexts.insert(win, dummy);
    }

    // Borrow `&ImeContext` and `&mut ImeContext`, then fire XIM preedit callbacks with the
    // originally registered pointer.
    {
        let entry = contexts.get_mut(&42).and_then(Option::as_mut).expect("ctx present");
        assert!(entry.is_allowed());
        entry.set_allowed(false);
        entry.set_allowed(true);

        // SAFETY: `registered_ptr` belongs to the live `ImeContext` in `contexts`.
        unsafe {
            assert_eq!(preedit_start_cb(entry.ic, registered_ptr, ptr::null_mut()), -1);
        }
        let text_bytes = CString::new("漢").expect("valid UTF-8");
        let mut xim_text = XIMText {
            length: 1,
            feedback: ptr::null_mut(),
            encoding_is_wchar: 0,
            string: text_bytes.as_ptr().cast_mut(),
        };
        let mut draw = XIMPreeditDrawCallbackStruct {
            caret: 1,
            chg_first: 0,
            chg_length: 0,
            text: ptr::from_mut(&mut xim_text),
        };
        // SAFETY: `registered_ptr` and `draw` are live and valid for the duration of the call.
        unsafe {
            assert_eq!(
                preedit_draw_cb(entry.ic, registered_ptr, ptr::from_mut(&mut draw).cast()),
                0
            );
        }
    }

    assert_eq!(rx.try_recv(), Ok((42, ImeEvent::Start)));
    assert_eq!(rx.try_recv(), Ok((42, ImeEvent::Update("漢".to_owned(), "漢".len()))));

    // Move `ImeContext` by value into a simulated `destroy_context`, invoking `preedit_done_cb`
    // as Xlib can during `XDestroyIC`, before `drop(ctx)` frees `PreeditClientData`.
    let removed = contexts.remove(&42).flatten().expect("removed ctx");
    let destroy = |ctx: ImeContext| {
        // SAFETY: `ctx` is still live and owns `registered_ptr` until `drop(ctx)` below.
        unsafe {
            assert_eq!(preedit_done_cb(ctx.ic, registered_ptr, ptr::null_mut()), 0);
        }
        assert_eq!(rx.try_recv(), Ok((42, ImeEvent::End)));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        drop(ctx);
    };
    destroy(removed);

    // Once `ImeContext` drops after `XDestroyIC`, `OwnedClientData` frees `PreeditClientData` and
    // drops the sole `Sender`, disconnecting `rx`.
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
}

#[test]
fn non_preedit_and_fallback_contexts_do_not_retain_client_data() {
    // 1. Non-preedit context: never allocates/retains `PreeditClientData`.
    let (tx, rx) = mpsc::channel();
    let ctx = ImeContext::new_with(
        7,
        false,
        false,
        tx,
        |_| unreachable!("preedit path should not run"),
        |is_fallback| {
            assert!(!is_fallback);
            fake_ic(0x3000)
        },
    )
    .expect("simple context");
    assert!(!ctx.has_preedit_style());
    assert!(ctx._client_data.is_none());
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
    drop(ctx);

    // 2. Preedit creation fails -> immediately reclaims `PreeditClientData` and falls back.
    let (tx, rx) = mpsc::channel();
    let mut saw_non_null_client_ptr = false;
    let ctx = ImeContext::new_with(
        8,
        true,
        true,
        tx,
        |client_ptr| {
            saw_non_null_client_ptr = !client_ptr.is_null();
            ptr::null_mut()
        },
        |is_fallback| {
            assert!(is_fallback);
            fake_ic(0x3001)
        },
    )
    .expect("fallback context");
    assert!(saw_non_null_client_ptr);
    assert!(!ctx.has_preedit_style());
    assert!(ctx._client_data.is_none());
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
    drop(ctx);

    // 3. Both preedit and fallback `XCreateIC` fail -> returns `None` and frees `PreeditClientData`.
    let (tx, rx) = mpsc::channel();
    let ctx = ImeContext::new_with(
        9,
        true,
        true,
        tx,
        |_| ptr::null_mut(),
        |is_fallback| {
            assert!(is_fallback);
            ptr::null_mut()
        },
    );
    assert!(ctx.is_none());
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
}
