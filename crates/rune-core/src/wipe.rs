//! Volatile string/byte zeroization and constant-time equality shared by `rune-core::keys`,
//! `rune-edit`, `rune-transfer`, and `rune` without pulling `zeroize` or `rune-edit` into lean
//! builds.

/// Overwrites every byte in `buf` with zeros using volatile writes and a `SeqCst` compiler fence
/// so the compiler cannot eliminate the store.
#[allow(unsafe_code)]
#[doc(hidden)]
pub fn wipe_bytes(buf: &mut [u8]) {
    if buf.is_empty() {
        return;
    }
    let (p, len) = (buf.as_mut_ptr(), buf.len());
    // SAFETY: `p` is valid for `len` writable bytes from the unique slice `buf`; only zeros are
    // written, and each `u64` write targets an 8-byte-aligned offset within `len`.
    unsafe {
        let head = p.align_offset(8).min(len);
        let mut i = 0;
        while i < head { std::ptr::write_volatile(p.add(i), 0u8); i += 1; }
        while i + 8 <= len { std::ptr::write_volatile(p.add(i).cast::<u64>(), 0); i += 8; }
        while i < len { std::ptr::write_volatile(p.add(i), 0u8); i += 1; }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Overwrites every byte `s` holds, its spare capacity too, with zeros the compiler can't leave
/// out (volatile writes and a fence, as `zeroize`), then empties it. Eight bytes a write, not
/// one: a 1.7 MB draft's copy goes in a tenth of a millisecond, where a byte at a time was most
/// of one on every frame a long draft's field was built.
#[allow(unsafe_code)]
#[doc(hidden)]
pub fn wipe(s: &mut String) {
    if s.capacity() == 0 {
        return;
    }
    // SAFETY: only zeros are written, inside the allocation (`capacity` bytes from its start),
    // each at an address aligned for what's written there; the length is reset to 0 after.
    unsafe {
        let v = s.as_mut_vec();
        let (p, cap) = (v.as_mut_ptr(), v.capacity());
        let head = p.align_offset(8).min(cap);
        let mut i = 0;
        while i < head { std::ptr::write_volatile(p.add(i), 0u8); i += 1; }
        while i + 8 <= cap { std::ptr::write_volatile(p.add(i).cast::<u64>(), 0); i += 8; }
        while i < cap { std::ptr::write_volatile(p.add(i), 0u8); i += 1; }
        v.set_len(0);
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Constant-time-over-shared-content equality for byte slices: folds `a.len() ^ b.len()` and every
/// shared byte's XOR into `diff` without exiting early on the first differing byte.
#[doc(hidden)]
pub fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= usize::from(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

/// Document text kept aside (an undo step's, a snapshot's, a clipboard payload's): wiped when it
/// goes, as a field's own text is.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wiped(pub String);

impl std::ops::Deref for Wiped {
    type Target = String;
    fn deref(&self) -> &String {
        &self.0
    }
}

impl std::ops::DerefMut for Wiped {
    fn deref_mut(&mut self) -> &mut String {
        &mut self.0
    }
}

impl Drop for Wiped {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}
