//! Thread-local edit/preedit splice hints and shared prefix/suffix byte-diff helpers.

const XXH_PRIME1: u64 = 0x9E37_79B1_85EB_CA87;
const XXH_PRIME2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const XXH_PRIME3: u64 = 0x1656_67B1_9E37_79F9;
const XXH_PRIME4: u64 = 0x85EB_CA77_C2B2_AE63;
const XXH_PRIME5: u64 = 0x27D4_EB2F_1656_67C5;

#[inline]
const fn xxh_round(acc: u64, lane: u64) -> u64 {
    acc.wrapping_add(lane.wrapping_mul(XXH_PRIME2))
        .rotate_left(31)
        .wrapping_mul(XXH_PRIME1)
}

#[inline]
const fn xxh_merge_round(acc: u64, val: u64) -> u64 {
    (acc ^ xxh_round(0, val))
        .wrapping_mul(XXH_PRIME1)
        .wrapping_add(XXH_PRIME4)
}

#[inline]
const fn xxh_merge_lanes(v1: u64, v2: u64, v3: u64, v4: u64) -> u64 {
    let h = v1
        .rotate_left(1)
        .wrapping_add(v2.rotate_left(7))
        .wrapping_add(v3.rotate_left(12))
        .wrapping_add(v4.rotate_left(18));
    let h = xxh_merge_round(h, v1);
    let h = xxh_merge_round(h, v2);
    let h = xxh_merge_round(h, v3);
    xxh_merge_round(h, v4)
}

#[inline]
fn xxh_read_u64_le(bytes: &[u8]) -> u64 {
    u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

#[inline]
fn xxh_read_u32_le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[inline]
fn xxh_finalize_tail(mut h: u64, mut rem: &[u8]) -> u64 {
    while rem.len() >= 8 {
        let k1 = xxh_round(0, xxh_read_u64_le(rem));
        h = (h ^ k1)
            .rotate_left(27)
            .wrapping_mul(XXH_PRIME1)
            .wrapping_add(XXH_PRIME4);
        rem = &rem[8..];
    }
    if rem.len() >= 4 {
        let k1 = u64::from(xxh_read_u32_le(rem)).wrapping_mul(XXH_PRIME1);
        h = (h ^ k1)
            .rotate_left(23)
            .wrapping_mul(XXH_PRIME2)
            .wrapping_add(XXH_PRIME3);
        rem = &rem[4..];
    }
    for &b in rem {
        h = (h ^ u64::from(b).wrapping_mul(XXH_PRIME5))
            .rotate_left(11)
            .wrapping_mul(XXH_PRIME1);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(XXH_PRIME2);
    h ^= h >> 29;
    h = h.wrapping_mul(XXH_PRIME3);
    h ^ (h >> 32)
}

/// Streaming 4-lane seed-0 `XXH64` hasher matching [`fx_hash_bytes`] across arbitrary chunk
/// boundaries, so splice edits and IME preedit displays hash their shared prefix once and clone
/// this `Copy` state before feeding their diverging tails.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct TextHasher {
    total_len: u64,
    v1: u64,
    v2: u64,
    v3: u64,
    v4: u64,
    mem: [u8; 32],
    mem_len: usize,
    large: bool,
}

impl TextHasher {
    #[inline]
    pub const fn new() -> Self {
        Self {
            total_len: 0,
            v1: XXH_PRIME1.wrapping_add(XXH_PRIME2),
            v2: XXH_PRIME2,
            v3: 0,
            v4: 0u64.wrapping_sub(XXH_PRIME1),
            mem: [0u8; 32],
            mem_len: 0,
            large: false,
        }
    }

    #[inline]
    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        let fill = 32 - self.mem_len;
        if data.len() < fill {
            let end = self.mem_len + data.len();
            self.mem[self.mem_len..end].copy_from_slice(data);
            self.mem_len = end;
            return;
        }
        if self.mem_len > 0 {
            self.mem[self.mem_len..32].copy_from_slice(&data[..fill]);
            self.v1 = xxh_round(self.v1, xxh_read_u64_le(&self.mem[0..8]));
            self.v2 = xxh_round(self.v2, xxh_read_u64_le(&self.mem[8..16]));
            self.v3 = xxh_round(self.v3, xxh_read_u64_le(&self.mem[16..24]));
            self.v4 = xxh_round(self.v4, xxh_read_u64_le(&self.mem[24..32]));
            self.large = true;
            self.mem_len = 0;
            data = &data[fill..];
        }
        if data.len() >= 32 {
            let (mut v1, mut v2, mut v3, mut v4) = (self.v1, self.v2, self.v3, self.v4);
            let mut chunks = data.chunks_exact(32);
            for chunk in chunks.by_ref() {
                v1 = xxh_round(v1, xxh_read_u64_le(&chunk[0..8]));
                v2 = xxh_round(v2, xxh_read_u64_le(&chunk[8..16]));
                v3 = xxh_round(v3, xxh_read_u64_le(&chunk[16..24]));
                v4 = xxh_round(v4, xxh_read_u64_le(&chunk[24..32]));
            }
            (self.v1, self.v2, self.v3, self.v4) = (v1, v2, v3, v4);
            self.large = true;
            data = chunks.remainder();
        }
        if !data.is_empty() {
            self.mem[..data.len()].copy_from_slice(data);
            self.mem_len = data.len();
        }
    }

    #[inline]
    pub fn finish(&self) -> u64 {
        let base = if self.large {
            xxh_merge_lanes(self.v1, self.v2, self.v3, self.v4)
        } else {
            XXH_PRIME5
        };
        xxh_finalize_tail(base.wrapping_add(self.total_len), &self.mem[..self.mem_len])
    }
}

impl Default for TextHasher {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

/// Fast 4-lane seed-0 `XXH64` fingerprint shared across `rune-edit`, `rune-text`, and `rune-el`
/// to verify document identity across `LastEdit` and IME preedit splice hints without retaining a
/// duplicate `Rc<str>` copy.
#[inline]
#[doc(hidden)]
pub fn fx_hash_bytes(bytes: &[u8]) -> u64 {
    let mut chunks = bytes.chunks_exact(32);
    let base = if bytes.len() >= 32 {
        let mut v1 = XXH_PRIME1.wrapping_add(XXH_PRIME2);
        let mut v2 = XXH_PRIME2;
        let mut v3 = 0u64;
        let mut v4 = 0u64.wrapping_sub(XXH_PRIME1);
        for chunk in chunks.by_ref() {
            v1 = xxh_round(v1, xxh_read_u64_le(&chunk[0..8]));
            v2 = xxh_round(v2, xxh_read_u64_le(&chunk[8..16]));
            v3 = xxh_round(v3, xxh_read_u64_le(&chunk[16..24]));
            v4 = xxh_round(v4, xxh_read_u64_le(&chunk[24..32]));
        }
        xxh_merge_lanes(v1, v2, v3, v4)
    } else {
        XXH_PRIME5
    };
    xxh_finalize_tail(base.wrapping_add(bytes.len() as u64), chunks.remainder())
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
    pub prev_edit: Option<EditSplice>,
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

rune_core::tls::thread_local! {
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

fn splice_from_tuple(
    (prev_rev, new_rev, prev_hash, new_hash, at, removed, inserted): (
        u64, u64, u64, u64, u32, u32, u32,
    ),
) -> EditSplice {
    EditSplice { prev_rev, new_rev, prev_hash, new_hash, at, removed, inserted }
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
        prev_edit: None,
        last_edit: last_edit.map(splice_from_tuple),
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
        prev_edit: None,
        last_edit: last_edit.map(splice_from_tuple),
    };
    insert_edit_hint(hint);
}

/// Attaches the immediately preceding single-range edit splice to an existing [`EditHint`] for
/// `(ptr, len, model_id, rev)` so layout can keep the untouched middle between two edits.
#[doc(hidden)]
pub fn note_prev_edit_hint(
    ptr: usize,
    len: usize,
    model_id: u64,
    rev: u64,
    prev_edit: Option<(u64, u64, u64, u64, u32, u32, u32)>,
) {
    EDIT_HINTS
        .try_with(|cell| {
            let Ok(mut state) = cell.try_borrow_mut() else {
                return;
            };
            if let Some(slot) = state
                .0
                .iter_mut()
                .flatten()
                .find(|h| h.ptr == ptr && h.len == len && h.model_id == model_id && h.rev == rev)
            {
                slot.prev_edit = prev_edit.map(splice_from_tuple);
                slot.certified_shape_key = None;
            }
        })
        .ok();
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
    let hash = lookup_edit_hint(content)?.content_hash();
    (hash == fx_hash_bytes(content.as_bytes())).then_some(hash)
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

#[cfg(test)]
#[path = "hints_tests.rs"]
mod tests;
