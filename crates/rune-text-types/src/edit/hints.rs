//! Thread-local edit/preedit splice hints and shared prefix/suffix byte-diff helpers.

/// Fast 64-bit FxHash matching `rune_edit::secure::fx_hash_bytes` to verify document identity
/// across `LastEdit` and IME preedit splice hints without retaining a duplicate `Rc<str>` copy.
#[inline]
#[doc(hidden)]
pub fn fx_hash_bytes(bytes: &[u8]) -> u64 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mut h = 0u64;
    let (chunks, rem) = bytes.as_chunks::<8>();
    for &chunk in chunks {
        h = (h.rotate_left(5) ^ u64::from_le_bytes(chunk)).wrapping_mul(K);
    }
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        h = (h.rotate_left(5) ^ u64::from_le_bytes(tail)).wrapping_mul(K);
    }
    (h.rotate_left(5) ^ bytes.len() as u64).wrapping_mul(K)
}

/// Byte-level splice bounds and pre/post content hashes recorded by an upstream `TextEdit` edit.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct EditSplice {
    pub prev_rev: u64,
    pub new_rev: u64,
    pub prev_hash: u64,
    pub new_hash: u64,
    pub at: u32,
    pub removed: u32,
    pub inserted: u32,
}

/// Active IME preedit splice layered over a `TextEdit`'s committed base text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct DisplaySplice {
    pub display_hash: u64,
    pub at: u32,
    pub removed: u32,
    pub inserted: u32,
}

/// Model identity, revision, content hash, optional IME preedit splice, and optional single-range
/// edit splice hint registered for a `TextEdit` buffer `(ptr, len)` just before layout.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct EditHint {
    ptr: usize,
    len: usize,
    pub model_id: u64,
    pub rev: u64,
    pub text_hash: u64,
    pub preedit: Option<DisplaySplice>,
    /// Optional `TextInput::shape_key` bound to this exact certified `(ptr, len, content_hash)`
    /// snapshot in the same commit; when matched, `reuse_bounds` skips re-hashing `content`.
    pub certified_shape_key: Option<u64>,
    pub last_edit: Option<EditSplice>,
}

impl EditHint {
    /// Expected FxHash of the live layout `content` slice (`display_hash` during IME preedit,
    /// committed `text_hash` otherwise).
    #[inline]
    #[doc(hidden)]
    pub fn content_hash(self) -> u64 {
        self.preedit.map_or(self.text_hash, |p| p.display_hash)
    }
}

const EDIT_HINT_SLOTS: usize = 8;

thread_local! {
    static EDIT_HINTS: std::cell::RefCell<([Option<EditHint>; EDIT_HINT_SLOTS], usize)> =
        const { std::cell::RefCell::new(([None; EDIT_HINT_SLOTS], 0)) };
}

fn insert_edit_hint(hint: EditHint) {
    EDIT_HINTS
        .try_with(|cell| {
            let Ok(mut state) = cell.try_borrow_mut() else {
                return;
            };
            if let Some(slot) = state.0.iter_mut().find(|s| s.is_some_and(|h| h.ptr == hint.ptr)) {
                *slot = Some(hint);
                return;
            }
            if let Some(slot) = state.0.iter_mut().find(|s| s.is_none()) {
                *slot = Some(hint);
                return;
            }
            let idx = state.1 % EDIT_HINT_SLOTS;
            state.0[idx] = Some(hint);
            state.1 = (idx + 1) % EDIT_HINT_SLOTS;
        })
        .ok();
}

#[doc(hidden)]
pub fn note_edit_hint(
    ptr: usize,
    len: usize,
    model_id: u64,
    rev: u64,
    text_hash: u64,
    last_edit: Option<(u64, u64, u64, u64, u32, u32, u32)>,
) {
    let hint = EditHint {
        ptr,
        len,
        model_id,
        rev,
        text_hash,
        preedit: None,
        certified_shape_key: None,
        last_edit: last_edit.map(|(prev_rev, new_rev, prev_hash, new_hash, at, removed, inserted)| EditSplice {
            prev_rev,
            new_rev,
            prev_hash,
            new_hash,
            at,
            removed,
            inserted,
        }),
    };
    insert_edit_hint(hint);
}

#[doc(hidden)]
pub fn note_preedit_hint(
    ptr: usize,
    len: usize,
    model_id: u64,
    rev: u64,
    text_hash: u64,
    preedit: (u64, u32, u32, u32),
    last_edit: Option<(u64, u64, u64, u64, u32, u32, u32)>,
) {
    let (display_hash, at, removed, inserted) = preedit;
    let hint = EditHint {
        ptr,
        len,
        model_id,
        rev,
        text_hash,
        preedit: Some(DisplaySplice { display_hash, at, removed, inserted }),
        certified_shape_key: None,
        last_edit: last_edit.map(|(prev_rev, new_rev, prev_hash, new_hash, at, removed, inserted)| EditSplice {
            prev_rev,
            new_rev,
            prev_hash,
            new_hash,
            at,
            removed,
            inserted,
        }),
    };
    insert_edit_hint(hint);
}

#[doc(hidden)]
pub fn certify_edit_hint_shape(ptr: usize, len: usize, content_hash: u64, shape_key: u64) {
    EDIT_HINTS
        .try_with(|cell| {
            let Ok(mut state) = cell.try_borrow_mut() else {
                return;
            };
            if let Some(slot) = state
                .0
                .iter_mut()
                .flatten()
                .find(|h| h.ptr == ptr && h.len == len && h.content_hash() == content_hash)
            {
                slot.certified_shape_key = Some(shape_key);
            }
        })
        .ok();
}

#[doc(hidden)]
pub fn hint_content_hash(content: &str) -> Option<u64> {
    lookup_edit_hint(content).map(EditHint::content_hash)
}

#[doc(hidden)]
pub fn evict_model_edit_hints(model_id: u64) {
    EDIT_HINTS
        .try_with(|cell| {
            let Ok(mut state) = cell.try_borrow_mut() else {
                return;
            };
            for slot in &mut state.0 {
                if slot.is_some_and(|h| h.model_id == model_id) {
                    *slot = None;
                }
            }
        })
        .ok();
}

#[doc(hidden)]
pub fn clear_edit_hints() {
    EDIT_HINTS
        .try_with(|cell| {
            if let Ok(mut state) = cell.try_borrow_mut() {
                state.0 = [None; EDIT_HINT_SLOTS];
                state.1 = 0;
            }
        })
        .ok();
}

#[doc(hidden)]
pub fn lookup_edit_hint(content: &str) -> Option<EditHint> {
    let ptr = content.as_ptr().addr();
    let len = content.len();
    EDIT_HINTS
        .try_with(|cell| {
            let Ok(state) = cell.try_borrow() else {
                return None;
            };
            state.0.iter().copied().flatten().find(|h| h.ptr == ptr && h.len == len)
        })
        .ok()
        .flatten()
}

/// How many bytes two texts share from their start: compared 4 KB at a time (one memcmp each;
/// a 1.7 MB paste in a few dozen), then byte by byte inside the first block that differs.
pub fn common_start(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut at = 0;
    while at + 4096 <= n && a[at..at + 4096] == b[at..at + 4096] { at += 4096; }
    at + a[at..n].iter().zip(&b[at..n]).take_while(|(x, y)| x == y).count()
}

/// How many bytes two texts share at their end, as `common_start` counts.
pub fn common_end(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut at = 0;
    while at + 4096 <= n && a[a.len() - at - 4096..a.len() - at] == b[b.len() - at - 4096..b.len() - at] { at += 4096; }
    at + a[..a.len() - at].iter().rev().zip(b[..b.len() - at].iter().rev()).take(n - at).take_while(|(x, y)| x == y).count()
}
