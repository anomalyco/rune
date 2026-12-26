use std::ffi::{c_char, c_int};
use std::ptr::{self, NonNull};
use std::sync::mpsc;

use super::super::ImeEvent;
use super::super::ffi::{XIMPreeditDrawCallbackStruct, XIMText, XPointer};
use super::{PreeditClientData, decode_xim_multibyte, preedit_draw_cb};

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
