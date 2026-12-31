use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr::{self, NonNull};
use std::sync::mpsc::{self, TryRecvError};

use rune_core::FxHashMap;

use super::super::ImeEvent;
use super::super::ffi::{
    XBufferOverflow, XIMPreeditCallbacks, XIMPreeditDrawCallbackStruct, XIMPreeditNone,
    XIMPreeditNothing, XIMStatusNone, XIMStatusNothing, XIMText, XLookupBoth, XLookupChars,
    XPointer,
};
use super::{
    AllowTransition, ImeContext, MAX_XIM_COMMIT_BYTES, OwnedClientData, PreeditClientData,
    decode_xim_multibyte, lookup_utf8_with, preedit_done_cb, preedit_draw_cb, preedit_start_cb,
};

/// Two-page anonymous mapping whose second page is `PROT_NONE`, so placing bytes flush against
/// the page boundary turns any 1-byte overread into an immediate fault.
struct GuardedPage {
    base: *mut u8,
    page_size: usize,
}

impl GuardedPage {
    fn new() -> Self {
        // SAFETY: `sysconf(_SC_PAGESIZE)` has no preconditions.
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        assert!(page_size > 0);
        let page_size = page_size as usize;
        // SAFETY: Anonymous private mapping of 2 pages.
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                page_size * 2,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(ptr, libc::MAP_FAILED, "mmap failed");
        // SAFETY: Second page is within the 2-page mapping above.
        let rc = unsafe { libc::mprotect(ptr.cast::<u8>().add(page_size).cast(), page_size, libc::PROT_NONE) };
        assert_eq!(rc, 0, "mprotect PROT_NONE failed");
        Self { base: ptr.cast::<u8>(), page_size }
    }

    /// Copies `bytes` right up against the `PROT_NONE` guard page and returns a pointer to the
    /// first byte.
    fn place_at_end(&mut self, bytes: &[u8]) -> *mut c_char {
        assert!(bytes.len() <= self.page_size);
        // SAFETY: `offset + bytes.len() == self.page_size`, strictly inside the writable page.
        unsafe {
            let dst = self.base.add(self.page_size - bytes.len());
            ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            dst.cast::<c_char>()
        }
    }
}

impl Drop for GuardedPage {
    fn drop(&mut self) {
        // SAFETY: `self.base` and `self.page_size * 2` match the `mmap` call in `new`.
        unsafe {
            libc::munmap(self.base.cast(), self.page_size * 2);
        }
    }
}

fn invoke_draw(
    data: &mut PreeditClientData,
    chg_first: c_int,
    chg_length: c_int,
    caret: c_int,
    text: Option<&mut XIMText>,
) {
    let mut draw = XIMPreeditDrawCallbackStruct {
        caret,
        chg_first,
        chg_length,
        text: text.map_or(ptr::null_mut(), ptr::from_mut),
    };
    let client_ptr: XPointer = ptr::from_mut(data).cast();
    let call_ptr: XPointer = ptr::from_mut(&mut draw).cast();
    // SAFETY: `data` and `draw` live for the duration of the callback invocation.
    let rc = unsafe { preedit_draw_cb(ptr::null_mut(), client_ptr, call_ptr) };
    assert_eq!(rc, 0);
}

#[test]
fn preedit_draw_cb_ignores_string_when_length_is_zero() {
    let (tx, rx) = mpsc::channel();
    let mut data = PreeditClientData { window: 42, sender: tx, text: vec!['x'] };

    // Non-null buffer containing text: `length == 0` must not read it and must clear the span.
    let mut stale = *b"stale\0";
    let mut text = XIMText {
        length: 0,
        feedback: ptr::null_mut(),
        encoding_is_wchar: 0,
        string: stale.as_mut_ptr().cast::<c_char>(),
    };
    invoke_draw(&mut data, 0, 1, 0, Some(&mut text));
    assert_eq!(rx.try_recv().unwrap(), (42, ImeEvent::Update(String::new(), 0)));

    // Non-null dangling pointer with `length == 0` must never be dereferenced.
    let mut text_dangling = XIMText {
        length: 0,
        feedback: ptr::null_mut(),
        encoding_is_wchar: 0,
        string: NonNull::<c_char>::dangling().as_ptr(),
    };
    invoke_draw(&mut data, 0, 0, 0, Some(&mut text_dangling));
    assert_eq!(rx.try_recv().unwrap(), (42, ImeEvent::Update(String::new(), 0)));
}

#[test]
fn preedit_draw_cb_reads_exact_non_nul_terminated_buffers_at_guard_page() {
    let mut guarded = GuardedPage::new();
    let cases: &[(&[u8], u16, &str, c_int, usize)] = &[
        (b"abc", 3, "abc", 2, 2),
        ("éЖ".as_bytes(), 2, "éЖ", 1, "é".len()),
        ("日本語".as_bytes(), 3, "日本語", 2, "日本".len()),
        ("🦀😀".as_bytes(), 2, "🦀😀", 1, "🦀".len()),
        ("aé日🦀".as_bytes(), 4, "aé日🦀", 3, "aé日".len()),
        // NUL-terminated buffer when `length` is larger (e.g. byte length instead of char count).
        ("日本語\0".as_bytes(), 9, "日本語", 3, "日本語".len()),
        // Truncated UTF-8 sequence followed immediately by NUL at the guard page boundary.
        (b"\xE6\x97\0", 4, "\u{FFFD}", 1, "\u{FFFD}".len()),
    ];

    for &(raw, length, expected, caret, expected_caret_byte) in cases {
        let (tx, rx) = mpsc::channel();
        let mut data = PreeditClientData { window: 7, sender: tx, text: Vec::new() };
        let ptr = guarded.place_at_end(raw);
        let mut text = XIMText {
            length,
            feedback: ptr::null_mut(),
            encoding_is_wchar: 0,
            string: ptr,
        };
        invoke_draw(&mut data, 0, 0, caret, Some(&mut text));
        assert_eq!(
            rx.try_recv().unwrap(),
            (7, ImeEvent::Update(expected.to_owned(), expected_caret_byte)),
            "failed for input {raw:?} with length={length}"
        );
    }
}

#[test]
fn preedit_draw_cb_bounds_length_and_handles_null_and_wchar() {
    let (tx, rx) = mpsc::channel();
    let mut data = PreeditClientData { window: 9, sender: tx, text: Vec::new() };

    // Buffer has more chars than `length`: only `length` chars are taken.
    let mut longer = *b"abcdef\0";
    let mut text = XIMText {
        length: 3,
        feedback: ptr::null_mut(),
        encoding_is_wchar: 0,
        string: longer.as_mut_ptr().cast::<c_char>(),
    };
    invoke_draw(&mut data, 0, 0, 3, Some(&mut text));
    assert_eq!(rx.try_recv().unwrap(), (9, ImeEvent::Update("abc".into(), 3)));

    // Embedded NUL stops early even when `length` is larger.
    let mut nul_early = *b"hi\0tail\0";
    let mut text_early = XIMText {
        length: 10,
        feedback: ptr::null_mut(),
        encoding_is_wchar: 0,
        string: nul_early.as_mut_ptr().cast::<c_char>(),
    };
    invoke_draw(&mut data, 1, 2, 3, Some(&mut text_early));
    assert_eq!(rx.try_recv().unwrap(), (9, ImeEvent::Update("ahi".into(), 3)));

    // `encoding_is_wchar != 0` does not read `string` as multibyte.
    let mut text_wchar = XIMText {
        length: 3,
        feedback: ptr::null_mut(),
        encoding_is_wchar: 1,
        string: NonNull::<c_char>::dangling().as_ptr(),
    };
    invoke_draw(&mut data, 0, 1, 0, Some(&mut text_wchar));
    assert_eq!(rx.try_recv().unwrap(), (9, ImeEvent::Update("hi".into(), 0)));

    // `draw.text == NULL` deletes the target range.
    invoke_draw(&mut data, 0, 2, 0, None);
    assert_eq!(rx.try_recv().unwrap(), (9, ImeEvent::Update(String::new(), 0)));
}

#[test]
fn decode_xim_multibyte_matches_from_utf8_lossy_on_ill_formed_sequences() {
    let cases: &[&[u8]] = &[
        b"",
        b"ascii",
        "é日🦀".as_bytes(),
        // Lone continuation / invalid lead bytes
        b"\x80",
        b"\xBFa\xFF",
        // Overlong encodings
        b"\xC0\xAF",
        b"\xC1\xBF",
        b"\xE0\x80\x80",
        b"\xF0\x80\x80\x80",
        // UTF-16 surrogate in UTF-8
        b"\xED\xA0\x80",
        b"\xED\xBF\xBF",
        // Above U+10FFFF
        b"\xF4\x90\x80\x80",
        b"\xF5\x80\x80\x80",
        // Truncated multi-byte sequences followed by ASCII or end-of-string
        b"\xC2",
        b"\xC2a",
        b"\xE6",
        b"\xE6\x97",
        b"\xE6\x97a",
        b"\xF0\x9F",
        b"\xF0\x9F\xA6",
        b"\xF0\x9F\xA6a",
    ];

    for &bytes in cases {
        let mut buf = bytes.to_vec();
        buf.push(0);
        // SAFETY: `buf` is NUL-terminated.
        let decoded = unsafe { decode_xim_multibyte(buf.as_ptr().cast::<c_char>(), u16::MAX) };
        let expected: Vec<char> = String::from_utf8_lossy(bytes).chars().collect();
        assert_eq!(decoded, expected, "mismatch for {bytes:?}");
    }
}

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

    let callbacks_style = XIMPreeditCallbacks | XIMStatusNothing;
    let nothing_style = XIMPreeditNothing | XIMStatusNothing;
    let ctx = ImeContext::new_with(
        42,
        true,
        callbacks_style,
        nothing_style,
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
            callbacks_style,
            nothing_style,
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
    let callbacks_style = XIMPreeditCallbacks | XIMStatusNothing;
    let nothing_style = XIMPreeditNothing | XIMStatusNothing;

    // 1. Non-preedit context: never allocates/retains `PreeditClientData`.
    let (tx, rx) = mpsc::channel();
    let ctx = ImeContext::new_with(
        7,
        false,
        callbacks_style,
        nothing_style,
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
        callbacks_style,
        nothing_style,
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
        callbacks_style,
        nothing_style,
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

#[test]
fn allow_transition_preserves_ime_capable_xic_and_upgrades_disabled_only() {
    let callbacks_style = XIMPreeditCallbacks | XIMStatusNothing;
    let nothing_style = XIMPreeditNothing | XIMStatusNothing;
    let none_style = XIMPreeditNone | XIMStatusNone;

    let make_simple = |win, allowed, preedit, none| {
        let (tx, _rx) = mpsc::channel();
        ImeContext::new_with(
            win,
            allowed,
            preedit,
            none,
            tx,
            |_| unreachable!("preedit path should not run"),
            |is_fallback| {
                assert!(!is_fallback);
                fake_ic(0x4000 + win as usize)
            },
        )
        .expect("simple context")
    };

    // 1. Default fcitx5 (UseOnTheSpot=False): neither XIMPreeditCallbacks nor XIMPreeditNone is
    //    advertised, so both styles resolve to XIMPreeditNothing | XIMStatusNothing. Keep the
    //    same XIC across initial enable, focus-out disable, and focus-in re-enable.
    let mut root_initial = make_simple(1, false, nothing_style, nothing_style);
    assert!(!root_initial.has_preedit_style());
    assert_eq!(root_initial.allow_transition(false), AllowTransition::Unchanged);
    assert_eq!(root_initial.allow_transition(true), AllowTransition::Reuse);
    root_initial.set_allowed(true);
    assert_eq!(root_initial.allow_transition(true), AllowTransition::Unchanged);
    assert_eq!(root_initial.allow_transition(false), AllowTransition::Reuse);
    root_initial.set_allowed(false);
    assert_eq!(root_initial.allow_transition(true), AllowTransition::Reuse);

    let mut root_enabled = make_simple(2, true, nothing_style, nothing_style);
    assert!(!root_enabled.has_preedit_style());
    assert_eq!(root_enabled.allow_transition(false), AllowTransition::Reuse);
    root_enabled.set_allowed(false);
    assert_eq!(root_enabled.allow_transition(true), AllowTransition::Reuse);

    // 2. Server with distinct XIMPreeditNone | XIMStatusNone and no callbacks: upgrade once on
    //    enable, then keep the enabled XIC across subsequent disable/enable toggles.
    let none_initial = make_simple(3, false, nothing_style, none_style);
    assert_eq!(none_initial.allow_transition(false), AllowTransition::Unchanged);
    assert_eq!(none_initial.allow_transition(true), AllowTransition::Recreate);

    let mut none_upgraded = make_simple(4, true, nothing_style, none_style);
    assert_eq!(none_upgraded.allow_transition(false), AllowTransition::Reuse);
    none_upgraded.set_allowed(false);
    assert_eq!(none_upgraded.allow_transition(true), AllowTransition::Reuse);

    // 3. On-the-spot server (XIMPreeditCallbacks): upgrade a disabled context on enable, then
    //    reuse both callback-backed and fallback-created XICs across disable/enable toggles.
    let cb_initial = make_simple(5, false, callbacks_style, nothing_style);
    assert_eq!(cb_initial.allow_transition(true), AllowTransition::Recreate);

    let cb_same_none = make_simple(6, false, callbacks_style, callbacks_style);
    assert_eq!(cb_same_none.allow_transition(true), AllowTransition::Recreate);

    let (tx, _rx) = mpsc::channel();
    let mut cb_enabled = ImeContext::new_with(
        7,
        true,
        callbacks_style,
        nothing_style,
        tx,
        |_| fake_ic(0x4007),
        |_| unreachable!("preedit creation succeeded"),
    )
    .expect("callback context");
    assert!(cb_enabled.has_preedit_style());
    assert_eq!(cb_enabled.allow_transition(false), AllowTransition::Reuse);
    cb_enabled.set_allowed(false);
    assert_eq!(cb_enabled.allow_transition(true), AllowTransition::Reuse);

    let (tx, _rx) = mpsc::channel();
    let mut cb_fallback = ImeContext::new_with(
        8,
        true,
        callbacks_style,
        nothing_style,
        tx,
        |_| ptr::null_mut(),
        |is_fallback| {
            assert!(is_fallback);
            fake_ic(0x4008)
        },
    )
    .expect("fallback context");
    assert!(!cb_fallback.has_preedit_style());
    assert_eq!(cb_fallback.allow_transition(false), AllowTransition::Reuse);
    cb_fallback.set_allowed(false);
    assert_eq!(cb_fallback.allow_transition(true), AllowTransition::Reuse);
}

#[test]
fn lookup_utf8_with_handles_chars_both_overflow_and_empty_statuses() {
    let sample = "你好";
    for status in [XLookupChars, XLookupBoth] {
        let got = lookup_utf8_with(|buf| {
            buf[..sample.len()].copy_from_slice(sample.as_bytes());
            (sample.len() as c_int, status)
        });
        assert_eq!(got, sample);
    }

    // Retry once with the exact reported byte length on XBufferOverflow (> 256 bytes).
    let long = "你好世界".repeat(32); // 384 bytes
    let mut calls = 0usize;
    let got_long = lookup_utf8_with(|buf| {
        calls += 1;
        if buf.len() < long.len() {
            (long.len() as c_int, XBufferOverflow)
        } else {
            buf[..long.len()].copy_from_slice(long.as_bytes());
            (long.len() as c_int, XLookupChars)
        }
    });
    assert_eq!(calls, 2);
    assert_eq!(got_long, long);

    // Non-positive or oversized XBufferOverflow does not retry.
    for bad_len in [0, -4, (MAX_XIM_COMMIT_BYTES + 1) as c_int] {
        let mut bad_calls = 0usize;
        let got = lookup_utf8_with(|_| {
            bad_calls += 1;
            (bad_len, XBufferOverflow)
        });
        assert_eq!(bad_calls, 1);
        assert!(got.is_empty());
    }

    // XLookupNone (1), XLookupKeySym (3), and zero/negative lengths yield empty strings.
    assert!(lookup_utf8_with(|_| (0, 1)).is_empty());
    assert!(lookup_utf8_with(|_| (0, 3)).is_empty());
    assert!(lookup_utf8_with(|_| (0, XLookupChars)).is_empty());
    assert!(lookup_utf8_with(|_| (-1, XLookupChars)).is_empty());

    // Reported length exceeding the buffer is clamped safely.
    let clamped = lookup_utf8_with(|buf| {
        buf.fill(b'a');
        ((buf.len() + 64) as c_int, XLookupChars)
    });
    assert_eq!(clamped.len(), 256);
    assert!(clamped.bytes().all(|b| b == b'a'));
}
