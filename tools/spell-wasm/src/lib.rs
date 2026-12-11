//! Standalone `wasm32-unknown-unknown` Hunspell engine (`spellbook`) loaded lazily by
//! `rune-spell` on browser targets.
//!
//! Exports a minimal C ABI (`memory`, `alloc`, `dealloc`, `out_ptr`, `load_dict`, `free_dict`,
//! `check_word`, `suggest`, `add_word`) with zero host imports, zero `wasm-bindgen`, and bounded
//! dictionary slots and buffers.

#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(not(all(target_arch = "wasm32", not(target_feature = "atomics"))))]
compile_error!("spell-wasm only supports single-threaded wasm32");

use std::alloc::{Layout, alloc as heap_alloc, dealloc as heap_dealloc};
use std::borrow::Cow;
use std::cell::RefCell;

#[allow(dead_code)]
#[path = "../../../crates/rune-spell/src/wire.rs"]
mod wire;

/// Maximum simultaneously loaded Hunspell dictionaries inside one guest instance.
const MAX_DICTS: usize = 16;
/// Maximum decoded UTF-8 byte size accepted for a single `.aff` or `.dic` buffer (64 MiB:
/// a 32 MiB Latin-1 dictionary can expand up to 2x as UTF-8, matching Linux `spellbook`).
const MAX_DECODED_BYTES: usize = 64 * 1024 * 1024;
/// Maximum single guest allocation via [`alloc`].
const MAX_ALLOC_BYTES: usize = MAX_DECODED_BYTES;
/// Maximum UTF-8 byte length of a single checked or suggested word.
const MAX_WORD_BYTES: usize = 512;
/// Maximum UTF-8 byte length of a single learned word (matching Linux).
const MAX_LEARNED_WORD_BYTES: usize = 256;
/// Output buffer capacity retained between `suggest` calls before shrinking.
const KEEP_OUTPUT_CAP: usize = 16 * 1024;
/// Suggestion scratch vector capacity retained between `suggest` calls before shrinking.
const KEEP_SCRATCH_CAP: usize = 64;

struct GuestState {
    dicts: [Option<spellbook::Dictionary>; MAX_DICTS],
    output: Vec<u8>,
    scratch: Vec<String>,
}

struct SingleThread<T>(RefCell<T>);

// SAFETY: `wasm32-unknown-unknown` without atomics is strictly single-threaded.
unsafe impl<T> Sync for SingleThread<T> {}

static STATE: SingleThread<GuestState> = SingleThread(RefCell::new(GuestState {
    dicts: [const { None }; MAX_DICTS],
    output: Vec::new(),
    scratch: Vec::new(),
}));

/// # Safety
///
/// When `len > 0`, `ptr` must point to `len` readable bytes previously returned by [`alloc`] that
/// remain live and immutable for the duration of the FFI entrypoint.
unsafe fn guest_slice<'a>(ptr: u32, len: u32, max_len: usize) -> Option<&'a [u8]> {
    let n = len as usize;
    if n == 0 {
        return Some(&[]);
    }
    if ptr == 0 || n > max_len {
        return None;
    }
    let raw = core::ptr::with_exposed_provenance::<u8>(ptr as usize);
    // SAFETY: Caller guarantees `ptr..ptr + len` was allocated via `alloc(len)` and remains
    // live and immutable for the duration of the FFI entrypoint.
    Some(unsafe { core::slice::from_raw_parts(raw, n) })
}

fn slot_index(dict_id: i32) -> Option<usize> {
    usize::try_from(dict_id).ok().filter(|&idx| idx < MAX_DICTS)
}

fn prepare_output(output: &mut Vec<u8>) {
    output.clear();
    if output.capacity() > KEEP_OUTPUT_CAP {
        output.shrink_to(KEEP_OUTPUT_CAP);
    }
}

fn clear_output() {
    let mut st = STATE.0.borrow_mut();
    prepare_output(&mut st.output);
}

/// Escapes a plain word for `spellbook::Dictionary::add`, which parses `.dic` lines where `/`
/// starts flags and `\\` escapes.
fn escape_dic_word(word: &str) -> Cow<'_, str> {
    if !word.contains(['/', '\\']) {
        return Cow::Borrowed(word);
    }
    let extra = word.bytes().filter(|&b| b == b'/' || b == b'\\').count();
    let mut escaped = String::with_capacity(word.len() + extra);
    for ch in word.chars() {
        if ch == '/' || ch == '\\' {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    Cow::Owned(escaped)
}

/// Allocates `len` unaligned bytes in guest linear memory for host input staging.
/// Returns `0` when `len == 0`, exceeds `MAX_ALLOC_BYTES`, or allocation fails.
#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: u32) -> u32 {
    let n = len as usize;
    if n == 0 || n > MAX_ALLOC_BYTES {
        return 0;
    }
    let Ok(layout) = Layout::from_size_align(n, 1) else {
        return 0;
    };
    // SAFETY: `n > 0` and alignment is 1, so `layout` is valid and non-zero-sized.
    let ptr = unsafe { heap_alloc(layout) };
    if ptr.is_null() {
        return 0;
    }
    ptr.expose_provenance() as u32
}

/// Releases a buffer previously allocated via [`alloc`].
#[unsafe(no_mangle)]
pub extern "C" fn dealloc(ptr: u32, len: u32) {
    let n = len as usize;
    if ptr == 0 || n == 0 || n > MAX_ALLOC_BYTES {
        return;
    }
    let Ok(layout) = Layout::from_size_align(n, 1) else {
        return;
    };
    let raw = core::ptr::with_exposed_provenance_mut::<u8>(ptr as usize);
    // SAFETY: `ptr` and `len` match a live allocation previously returned by `alloc(len)`.
    unsafe { heap_dealloc(raw, layout) };
}

/// Returns the linear-memory pointer of the most recent [`suggest`] wire output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn out_ptr() -> u32 {
    let st = STATE.0.borrow();
    st.output.as_ptr().addr() as u32
}

/// Parses a UTF-8 Hunspell `.aff` / `.dic` pair staged by the host and stores the resulting
/// dictionary in a bounded slot (`0..16`). Returns the dictionary handle ID (`>= 0`) on success,
/// or `-1` on invalid input, parse failure, or when all slots are occupied.
#[unsafe(no_mangle)]
pub extern "C" fn load_dict(aff_ptr: u32, aff_len: u32, dic_ptr: u32, dic_len: u32) -> i32 {
    if !STATE.0.borrow().dicts.iter().any(Option::is_none) {
        return -1;
    }
    // SAFETY: Host staged immutable UTF-8 `.aff` bytes via `alloc`.
    let Some(aff_bytes) = (unsafe { guest_slice(aff_ptr, aff_len, MAX_DECODED_BYTES) }) else {
        return -1;
    };
    // SAFETY: Host staged immutable UTF-8 `.dic` bytes via `alloc`.
    let Some(dic_bytes) = (unsafe { guest_slice(dic_ptr, dic_len, MAX_DECODED_BYTES) }) else {
        return -1;
    };
    if aff_bytes.is_empty() || dic_bytes.is_empty() {
        return -1;
    }
    let Ok(aff) = core::str::from_utf8(aff_bytes) else {
        return -1;
    };
    let Ok(dic) = core::str::from_utf8(dic_bytes) else {
        return -1;
    };
    let aff = aff.strip_prefix('\u{feff}').unwrap_or(aff);
    let dic = dic.strip_prefix('\u{feff}').unwrap_or(dic);

    let Ok(dict) = spellbook::Dictionary::new(aff, dic) else {
        return -1;
    };

    let mut st = STATE.0.borrow_mut();
    let Some((slot, entry)) = st
        .dicts
        .iter_mut()
        .enumerate()
        .find(|(_, slot)| slot.is_none())
    else {
        return -1;
    };
    *entry = Some(dict);
    slot as i32
}

/// Releases a dictionary previously loaded via [`load_dict`]. Out-of-range or already-free IDs
/// are ignored safely.
#[unsafe(no_mangle)]
pub extern "C" fn free_dict(dict_id: i32) {
    if let Some(idx) = slot_index(dict_id) {
        STATE.0.borrow_mut().dicts[idx] = None;
    }
}

/// Checks whether `word_ptr[..word_len]` is valid in `dict_id`.
/// Returns `1` if correct, `0` if misspelled, or `-1` on invalid handle or malformed UTF-8 input.
#[unsafe(no_mangle)]
pub extern "C" fn check_word(dict_id: i32, word_ptr: u32, word_len: u32) -> i32 {
    let Some(idx) = slot_index(dict_id) else {
        return -1;
    };
    // SAFETY: Host staged immutable UTF-8 word bytes via `alloc`.
    let Some(word_bytes) = (unsafe { guest_slice(word_ptr, word_len, MAX_WORD_BYTES) }) else {
        return -1;
    };
    if word_bytes.is_empty() {
        return -1;
    }
    let Ok(word) = core::str::from_utf8(word_bytes) else {
        return -1;
    };
    let st = STATE.0.borrow();
    let Some(dict) = st.dicts[idx].as_ref() else {
        return -1;
    };
    if dict.check(word) { 1 } else { 0 }
}

/// Adds a plain learned word to `dict_id`, escaping `/` and `\\` so `.dic` flag syntax cannot be
/// injected. Returns `1` on success, `0` if rejected by `spellbook`, or `-1` on invalid handle or
/// malformed input.
#[unsafe(no_mangle)]
pub extern "C" fn add_word(dict_id: i32, word_ptr: u32, word_len: u32) -> i32 {
    let Some(idx) = slot_index(dict_id) else {
        return -1;
    };
    // SAFETY: Host staged immutable UTF-8 word bytes via `alloc`.
    let Some(word_bytes) = (unsafe { guest_slice(word_ptr, word_len, MAX_LEARNED_WORD_BYTES) })
    else {
        return -1;
    };
    let Ok(word) = core::str::from_utf8(word_bytes) else {
        return -1;
    };
    let word = word.trim();
    if word.is_empty() || word.contains(['\n', '\r']) {
        return -1;
    }
    let escaped = escape_dic_word(word);
    let mut st = STATE.0.borrow_mut();
    let Some(dict) = st.dicts[idx].as_mut() else {
        return -1;
    };
    if dict.add(&escaped).is_ok() { 1 } else { 0 }
}

/// Computes up to `max_suggestions` replacement suggestions for `word_ptr[..word_len]` in
/// `dict_id`, writes them in the compact length-prefixed UTF-8 wire format into [`out_ptr`], and
/// returns the encoded byte length (`0` when empty or on invalid handle/input).
#[unsafe(no_mangle)]
pub extern "C" fn suggest(dict_id: i32, word_ptr: u32, word_len: u32, max_suggestions: u32) -> u32 {
    let Some(idx) = slot_index(dict_id) else {
        clear_output();
        return 0;
    };
    if max_suggestions == 0 {
        clear_output();
        return 0;
    }
    // SAFETY: Host staged immutable UTF-8 word bytes via `alloc`.
    let Some(word_bytes) = (unsafe { guest_slice(word_ptr, word_len, MAX_WORD_BYTES) }) else {
        clear_output();
        return 0;
    };
    if word_bytes.is_empty() {
        clear_output();
        return 0;
    }
    let Ok(word) = core::str::from_utf8(word_bytes) else {
        clear_output();
        return 0;
    };

    let mut st = STATE.0.borrow_mut();
    let GuestState {
        dicts,
        output,
        scratch,
    } = &mut *st;
    prepare_output(output);
    let Some(dict) = dicts[idx].as_ref() else {
        return 0;
    };
    scratch.clear();
    dict.suggest(word, scratch);
    let len = wire::encode_suggestions_clamped(scratch, max_suggestions as usize, output);
    scratch.clear();
    if scratch.capacity() > KEEP_SCRATCH_CAP {
        scratch.shrink_to(KEEP_SCRATCH_CAP);
    }
    len as u32
}
