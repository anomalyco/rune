//! Volatile in-place zeroization (`Zeroize`) and drop-zeroizing wrapper (`Zeroizing<Z>`), layered
//! on `crate::wipe` so workspace crates do not need the external `zeroize` crate.

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{Ordering, compiler_fence};
use std::{fmt, mem, ptr};

/// Overwrites a value with zeros using volatile stores so the compiler cannot eliminate the wipe.
pub trait Zeroize {
    /// Overwrites `self` (including spare capacity on heap buffers) with zeros.
    fn zeroize(&mut self);
}

#[allow(unsafe_code)]
#[inline]
fn zeroize_volatile<T: Copy>(dst: &mut T, zero: T) {
    // SAFETY: `dst` is a valid, properly aligned, uniquely borrowed mutable reference.
    unsafe { ptr::write_volatile(ptr::from_mut(dst), zero) };
    compiler_fence(Ordering::SeqCst);
}

macro_rules! impl_zeroize_prim {
    ($($t:ty => $zero:expr),+ $(,)?) => {
        $(impl Zeroize for $t {
            #[inline]
            fn zeroize(&mut self) { zeroize_volatile(self, $zero); }
        })+
    };
}

impl_zeroize_prim!(
    u8 => 0, u16 => 0, u32 => 0, u64 => 0, u128 => 0, usize => 0,
    i8 => 0, i16 => 0, i32 => 0, i64 => 0, i128 => 0, isize => 0,
    bool => false, char => '\0',
);

impl Zeroize for () {
    #[inline]
    fn zeroize(&mut self) {}
}
impl Zeroize for [u8] {
    #[inline]
    fn zeroize(&mut self) {
        crate::wipe::wipe_bytes(self);
    }
}
impl Zeroize for String {
    #[inline]
    fn zeroize(&mut self) {
        crate::wipe::wipe(self);
    }
}
impl<Z: Zeroize, const N: usize> Zeroize for [Z; N] {
    #[inline]
    fn zeroize(&mut self) {
        for item in self {
            item.zeroize();
        }
    }
}
impl<Z: Zeroize> Zeroize for Vec<Z> {
    #[allow(unsafe_code)]
    fn zeroize(&mut self) {
        for item in self.iter_mut() {
            item.zeroize();
        }
        let (elem_size, spare) = (mem::size_of::<Z>(), self.spare_capacity_mut());
        if elem_size > 0
            && let Some(byte_len) = spare.len().checked_mul(elem_size)
            && byte_len > 0
        {
            let ptr = spare.as_mut_ptr().cast::<u8>();
            // SAFETY: `spare` is uniquely borrowed for `byte_len` writable bytes (`elem_size > 0`,
            // no overflow); raw volatile writes avoid forming a reference to uninitialized memory.
            unsafe {
                for i in 0..byte_len {
                    ptr::write_volatile(ptr.add(i), 0u8);
                }
            }
        }
        compiler_fence(Ordering::SeqCst);
        self.clear();
    }
}
// Matches upstream `zeroize` 1.9.1: zeroize and drop `Some`, scrub raw bytes, then restore `None`.
impl<Z: Zeroize> Zeroize for Option<Z> {
    #[allow(unsafe_code)]
    fn zeroize(&mut self) {
        if let Some(value) = self {
            value.zeroize();
            *self = None;
        }
        let dst = ptr::from_mut(self);
        // SAFETY: `dst` is valid, aligned, and uniquely borrowed, with any `Some` already dropped.
        // Zeroing raw bytes clears stale payloads/padding; writing `None` restores niches safely.
        unsafe {
            for i in 0..mem::size_of::<Self>() {
                ptr::write_volatile(dst.cast::<u8>().add(i), 0u8);
            }
            ptr::write_volatile(dst, None);
        }
        compiler_fence(Ordering::SeqCst);
    }
}

/// Wrapper that calls [`Zeroize::zeroize`] on its inner value when dropped.
///
/// Redacts the inner value in [`fmt::Debug`] (without requiring `Z: fmt::Debug`) and zeroizes
/// `self` before overwriting it in [`Clone::clone_from`], matching upstream `zeroize` 1.9.1.
#[repr(transparent)]
#[derive(Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Zeroizing<Z: Zeroize>(Z);

impl<Z: Zeroize> fmt::Debug for Zeroizing<Z> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Zeroizing").finish_non_exhaustive()
    }
}

impl<Z: Zeroize + Clone> Clone for Zeroizing<Z> {
    #[inline]
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }

    #[inline]
    fn clone_from(&mut self, source: &Self) {
        self.0.zeroize();
        self.0.clone_from(&source.0);
    }
}

impl<Z: Zeroize> Zeroizing<Z> {
    /// Wraps `value` so it is zeroized when the returned guard is dropped.
    #[must_use]
    #[inline]
    pub fn new(value: Z) -> Self {
        Self(value)
    }
}
impl<Z: Zeroize> Drop for Zeroizing<Z> {
    #[inline]
    fn drop(&mut self) {
        self.0.zeroize();
    }
}
impl<Z: Zeroize> Deref for Zeroizing<Z> {
    type Target = Z;
    #[inline]
    fn deref(&self) -> &Z {
        &self.0
    }
}
impl<Z: Zeroize> DerefMut for Zeroizing<Z> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Z {
        &mut self.0
    }
}
impl<T: ?Sized, Z: AsRef<T> + Zeroize> AsRef<T> for Zeroizing<Z> {
    #[inline]
    fn as_ref(&self) -> &T {
        self.0.as_ref()
    }
}
impl<T: ?Sized, Z: AsMut<T> + Zeroize> AsMut<T> for Zeroizing<Z> {
    #[inline]
    fn as_mut(&mut self) -> &mut T {
        self.0.as_mut()
    }
}
impl<Z: Zeroize> From<Z> for Zeroizing<Z> {
    #[inline]
    fn from(value: Z) -> Self {
        Self(value)
    }
}
impl<Z: Zeroize> Zeroize for Zeroizing<Z> {
    #[inline]
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};
    fn z<T: Zeroize>(mut v: T) -> T {
        v.zeroize();
        v
    }
    fn check_spare<T>(mut v: Vec<T>, cap: usize) {
        assert!(v.is_empty() && v.capacity() == cap);
        let spare = v.spare_capacity_mut();
        for i in 0..spare.len() * mem::size_of::<T>() {
            // SAFETY: `spare` is valid and all `cap * size_of::<T>()` bytes were zeroed.
            let byte = unsafe { ptr::read_volatile(spare.as_ptr().cast::<u8>().add(i)) };
            assert_eq!(byte, 0, "offset {i}");
        }
    }
    fn check_vec<T: Zeroize>(mut v: Vec<T>, keep: usize) {
        v.truncate(keep);
        let cap = v.capacity();
        v.zeroize();
        check_spare(v, cap);
    }
    #[test]
    fn slices_arrays_and_scalars() {
        let mut buf = [0xAAu8; 25];
        buf[1..24].zeroize();
        assert_eq!((buf[0], &buf[1..24], buf[24]), (0xAA, &[0u8; 23][..], 0xAA));
        [0u8; 0].as_mut_slice().zeroize();
        assert_eq!((z([0xFFu8; 32]), z([u64::MAX; 8])), ([0; 32], [0; 8]));
        macro_rules! zeq { ($($v:expr => $e:expr),+ $(,)?) => { $(assert_eq!(z($v), $e);)+ }; }
        zeq!(
            1u8 => 0, 2u16 => 0, 3u32 => 0, 4u64 => 0, 5u128 => 0, 6usize => 0,
            -1i8 => 0, -2i16 => 0, -3i32 => 0, -4i64 => 0, -5i128 => 0, -6isize => 0, 'x' => '\0',
        );
        assert!(!z(true) && z(Some(9u8)).is_none() && z(None::<u8>).is_none());
        assert!(z(Some(true)).is_none());
    }
    #[test]
    fn heap_buffers_and_spare_capacity() {
        assert!(z(String::new()).is_empty());
        for clear_first in [false, true] {
            let mut s = String::from("0123456789abcdef0123456789abcdef");
            let cap = s.capacity();
            if clear_first {
                s.clear();
            }
            s.zeroize();
            check_spare(s.into_bytes(), cap);
        }
        check_vec::<u8>(Vec::new(), 0);
        check_vec(vec![0x5Au8; 41], 1);
        check_vec(vec![0xDEAD_BEEF_CAFE_BABEu64; 8], 2);
        check_vec(vec![(); 16], 16);
    }
    #[test]
    fn zeroizing_wrapper() {
        struct Spy(Rc<Cell<usize>>);
        impl Zeroize for Spy {
            fn zeroize(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        let hits = Rc::new(Cell::new(0));
        {
            let mut guard = Zeroizing::from(Spy(Rc::clone(&hits)));
            guard.zeroize();
            assert_eq!(hits.get(), 1);
        }
        assert_eq!(hits.get(), 2);
        let a = Zeroizing::new(String::from("abc"));
        let mut b = Zeroizing::from(String::from("abc"));
        let (as_s, as_b): (&str, &[u8]) = (a.as_ref(), a.as_ref());
        assert_eq!((a.as_str(), as_s, as_b), ("abc", "abc", b"abc".as_slice()));
        assert_eq!((&a, a.clone()), (&b, b.clone()));
        assert_eq!(format!("{a:?}"), "Zeroizing { .. }");
        b.push('d');
        let ms: &mut str = b.as_mut();
        ms.make_ascii_uppercase();
        assert_eq!(b.as_str(), "ABCD");
        assert!(Zeroizing::<String>::default().is_empty());
    }
    #[test]
    fn zeroizing_debug_redacts_and_clone_from_zeroizes() {
        let secret = Zeroizing::new(String::from("super-secret"));
        let dbg = format!("{secret:?}");
        assert_eq!(dbg, "Zeroizing { .. }");
        assert!(!dbg.contains("super-secret"));
        assert!(!format!("{secret:#?}").contains("super-secret"));

        struct NoDebug(u8);
        impl Zeroize for NoDebug {
            fn zeroize(&mut self) {
                self.0.zeroize();
            }
        }
        let opaque = Zeroizing::new(NoDebug(7));
        assert_eq!(opaque.0, 7);
        assert_eq!(format!("{opaque:?}"), "Zeroizing { .. }");

        struct Probe {
            val: u8,
            wipes: Rc<Cell<usize>>,
            wiped_before_copy: Rc<Cell<bool>>,
        }
        impl Zeroize for Probe {
            fn zeroize(&mut self) {
                self.val.zeroize();
                self.wipes.set(self.wipes.get() + 1);
            }
        }
        impl Clone for Probe {
            fn clone(&self) -> Self {
                Self {
                    val: self.val,
                    wipes: Rc::clone(&self.wipes),
                    wiped_before_copy: Rc::clone(&self.wiped_before_copy),
                }
            }
            fn clone_from(&mut self, source: &Self) {
                self.wiped_before_copy.set(self.val == 0);
                self.val = source.val;
            }
        }
        let (wipes, wiped_before_copy) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(false)));
        let mut dst = Zeroizing::new(Probe {
            val: 9,
            wipes: Rc::clone(&wipes),
            wiped_before_copy: Rc::clone(&wiped_before_copy),
        });
        let src = Zeroizing::new(Probe {
            val: 4,
            wipes: Rc::new(Cell::new(0)),
            wiped_before_copy: Rc::new(Cell::new(false)),
        });
        dst.clone_from(&src);
        assert_eq!(
            (dst.val, wipes.get(), wiped_before_copy.get()),
            (4, 1, true)
        );
        drop(dst);
        assert_eq!(wipes.get(), 2);

        let mut buf = Zeroizing::new(vec![0xAAu8; 32]);
        let cap = buf.capacity();
        buf.clone_from(&Zeroizing::new(vec![1u8, 2]));
        assert_eq!(buf.as_slice(), [1u8, 2].as_slice());
        assert_eq!(buf.capacity(), cap);
        for slot in buf.spare_capacity_mut() {
            // SAFETY: `Zeroizing::clone_from` zeroized all `cap` bytes before cloning `source`.
            let byte = unsafe { ptr::read_volatile(slot.as_ptr()) };
            assert_eq!(byte, 0);
        }

        let mut text = Zeroizing::new(String::from("super-secret-value"));
        text.clone_from(&Zeroizing::new(String::from("ok")));
        assert_eq!(text.as_str(), "ok");
    }
}
