//! Safe zero-TLS lazy virtual-row tag scoping for `virtual_rows` / `virtual_items`.
//!
//! Plain virtual rows that never invoke `memo`/`region`/`cached`/`build_scope_pass` avoid
//! `FxHasher` runs and `SCOPES` `RefCell` borrows; the first memo read materializes and caches
//! the bit-exact `virtual_row_tag(list_path, row_key)` for the remainder of the row.

use std::cell::Cell;
use std::hash::{Hash, Hasher};

const INLINE_VROW_KEY_MAX: usize = 24;

#[derive(Clone, Copy)]
#[doc(hidden)] pub enum VirtualRowScope {
    None,
    Tag(u64),
    Lazy {
        list_seed: usize,
        key_len: u8,
        key_buf: [u8; INLINE_VROW_KEY_MAX],
    },
}

rune_core::tls::thread_local! {
    static ACTIVE_VIRTUAL_ROW: Cell<VirtualRowScope> = const { Cell::new(VirtualRowScope::None) };
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub static LAZY_VROW_HASHES: Cell<u64> = const { Cell::new(0) };
}

struct VirtualRowGuard(VirtualRowScope);

impl Drop for VirtualRowGuard {
    #[inline]
    fn drop(&mut self) {
        ACTIVE_VIRTUAL_ROW.with(|c| c.set(self.0));
    }
}

/// Unwind-safe guard that resets `ACTIVE_VIRTUAL_ROW` to `None` while entering a nested
/// `memo::enter` scope and restores the outer tag if `SCOPES.with_borrow_mut` panics before
/// `Guard` takes ownership.
#[doc(hidden)] pub struct VirtualRowResetGuard(Option<VirtualRowScope>);

impl VirtualRowResetGuard {
    #[inline]
    #[doc(hidden)] pub fn enter() -> Self {
        Self(Some(
            ACTIVE_VIRTUAL_ROW.with(|c| c.replace(VirtualRowScope::None)),
        ))
    }

    #[inline]
    #[doc(hidden)] pub fn prev(&self) -> VirtualRowScope {
        self.0.unwrap_or(VirtualRowScope::None)
    }

    #[inline]
    #[doc(hidden)] pub fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for VirtualRowResetGuard {
    #[inline]
    fn drop(&mut self) {
        if let Some(prev) = self.0.take() {
            ACTIVE_VIRTUAL_ROW.with(|c| c.set(prev));
        }
    }
}

#[inline]
#[doc(hidden)] pub fn restore_active_virtual_row(prev: VirtualRowScope) {
    ACTIVE_VIRTUAL_ROW.with(|c| c.set(prev));
}

#[inline]
#[doc(hidden)] pub fn virtual_list_seed(list_path: &str) -> usize {
    let mut h = rune_core::fx::FxHasher::default();
    list_path.hash(&mut h);
    #[cfg(target_pointer_width = "64")]
    const ROTATE: u32 = 26;
    #[cfg(target_pointer_width = "32")]
    const ROTATE: u32 = 15;
    (h.finish() as usize).rotate_right(ROTATE)
}

#[inline]
pub(super) fn hash_str_bytes(h: &mut impl Hasher, bytes: &[u8]) {
    // Matches `impl Hash for str` (via default `Hasher::write_str`): raw bytes plus `0xff`.
    h.write(bytes);
    h.write_u8(0xff);
}

#[inline]
fn finish_virtual_row_tag_bytes(list_seed: usize, row_key: &[u8]) -> u64 {
    #[cfg(any(test, feature = "test-helpers"))]
    LAZY_VROW_HASHES.with(|c| c.set(c.get().wrapping_add(1)));
    let mut h = rune_core::fx::FxHasher::with_seed(list_seed);
    hash_str_bytes(&mut h, row_key);
    h.finish().max(1)
}

#[inline]
#[doc(hidden)] pub fn current_virtual_row() -> u64 {
    ACTIVE_VIRTUAL_ROW.with(|cell| match cell.get() {
        VirtualRowScope::None => 0,
        VirtualRowScope::Tag(tag) => tag,
        VirtualRowScope::Lazy {
            list_seed,
            key_len,
            key_buf,
        } => {
            let len = usize::from(key_len).min(INLINE_VROW_KEY_MAX);
            let tag = finish_virtual_row_tag_bytes(list_seed, &key_buf[..len]);
            cell.set(VirtualRowScope::Tag(tag));
            tag
        }
    })
}

#[inline]
#[doc(hidden)] pub fn in_virtual_row_eager<R>(tag: u64, f: impl FnOnce() -> R) -> R {
    let next = if tag == 0 {
        VirtualRowScope::None
    } else {
        VirtualRowScope::Tag(tag)
    };
    let _reset = VirtualRowGuard(ACTIVE_VIRTUAL_ROW.with(|c| c.replace(next)));
    f()
}

/// Like [`in_virtual_row_lazy`], accepting UTF-8 key bytes directly to avoid `from_utf8` on inline
/// row keys.
#[inline]
#[doc(hidden)] pub fn in_virtual_row_lazy_bytes<R>(list_seed: usize, row_key: &[u8], f: impl FnOnce() -> R) -> R {
    let next = if row_key.len() <= INLINE_VROW_KEY_MAX {
        let mut key_buf = [0u8; INLINE_VROW_KEY_MAX];
        key_buf[..row_key.len()].copy_from_slice(row_key);
        VirtualRowScope::Lazy {
            list_seed,
            key_len: row_key.len() as u8,
            key_buf,
        }
    } else {
        VirtualRowScope::Tag(finish_virtual_row_tag_bytes(list_seed, row_key))
    };
    let _reset = VirtualRowGuard(ACTIVE_VIRTUAL_ROW.with(|c| c.replace(next)));
    f()
}

#[inline]
#[doc(hidden)] pub fn in_virtual_row_lazy<R>(list_seed: usize, row_key: &str, f: impl FnOnce() -> R) -> R {
    in_virtual_row_lazy_bytes(list_seed, row_key.as_bytes(), f)
}
