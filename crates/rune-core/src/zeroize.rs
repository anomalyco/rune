//! Volatile in-place zeroization (`Zeroize`) and drop-zeroizing wrapper (`Zeroizing<Z>`), layered
//! on `crate::wipe` so workspace crates do not need the external `zeroize` crate.

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{Ordering, compiler_fence};
use std::{mem, ptr};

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
        let elem_size = mem::size_of::<Z>();
        if elem_size > 0 {
            let spare = self.spare_capacity_mut();
            if let Some(byte_len) = spare.len().checked_mul(elem_size)
                && byte_len > 0
            {
                let ptr = spare.as_mut_ptr().cast::<u8>();
                // SAFETY: `spare` is uniquely borrowed from `self`'s live allocation and covers
                // `byte_len` contiguous writable bytes (`elem_size > 0`, no overflow). Raw
                // volatile writes avoid forming a reference to uninitialized memory.
                unsafe {
                    for i in 0..byte_len {
                        ptr::write_volatile(ptr.add(i), 0u8);
                    }
                }
            }
        }
        compiler_fence(Ordering::SeqCst);
        self.clear();
    }
}
// Preserves the `Some`/`None` discriminant to match the `zeroize` crate.
impl<Z: Zeroize> Zeroize for Option<Z> {
    #[inline]
    fn zeroize(&mut self) {
        if let Some(value) = self {
            value.zeroize();
        }
    }
}

/// Wrapper that calls [`Zeroize::zeroize`] on its inner value when dropped.
///
/// Derives `Debug` (delegating to `Z`) to match `zeroize::Zeroizing`; types that must redact
/// secrets in debug output should wrap this in a newtype with a custom `Debug` implementation.
#[repr(transparent)]
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Zeroizing<Z: Zeroize>(Z);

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
impl<Z: Zeroize> AsRef<Z> for Zeroizing<Z> {
    #[inline]
    fn as_ref(&self) -> &Z {
        &self.0
    }
}
impl<Z: Zeroize> AsMut<Z> for Zeroizing<Z> {
    #[inline]
    fn as_mut(&mut self) -> &mut Z {
        &mut self.0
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
    unsafe fn assert_all_zero(ptr: *const u8, len: usize) {
        for i in 0..len {
            // SAFETY: Caller guarantees `ptr` is valid for `len` initialized readable bytes.
            let byte = unsafe { ptr::read_volatile(ptr.add(i)) };
            assert_eq!(byte, 0, "offset {i}");
        }
    }
    fn check_vec<T: Zeroize>(mut v: Vec<T>, keep: usize) {
        v.truncate(keep);
        let cap = v.capacity();
        v.zeroize();
        assert!(v.is_empty() && v.capacity() == cap);
        // SAFETY: `v` is alive with `cap * size_of::<T>()` zero-initialized bytes from `zeroize`.
        unsafe { assert_all_zero(v.as_ptr().cast::<u8>(), cap * mem::size_of::<T>()) };
    }
    #[test]
    fn slices_arrays_and_scalars() {
        let mut buf = [0xAAu8; 25];
        buf[1..24].zeroize();
        assert_eq!((buf[0], &buf[1..24], buf[24]), (0xAA, &[0u8; 23][..], 0xAA));
        let empty: &mut [u8] = &mut [];
        empty.zeroize();
        assert_eq!((z([0xFFu8; 32]), z([u64::MAX; 8])), ([0; 32], [0; 8]));
        macro_rules! zeq { ($($v:expr => $e:expr),+ $(,)?) => { $(assert_eq!(z($v), $e);)+ }; }
        zeq!(
            1u8 => 0, 2u16 => 0, 3u32 => 0, 4u64 => 0, 5u128 => 0, 6usize => 0,
            -1i8 => 0, -2i16 => 0, -3i32 => 0, -4i64 => 0, -5i128 => 0, -6isize => 0,
            'x' => '\0', Some(9u8) => Some(0), None::<u8> => None,
        );
        assert!(!z(true));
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
            assert!(s.is_empty() && s.capacity() == cap);
            // SAFETY: `s` is alive with `cap` bytes initialized to zero by `zeroize`.
            unsafe { assert_all_zero(s.as_ptr(), cap) };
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
        assert_eq!((&*a, a.as_ref().as_str()), (&*b, "abc"));
        assert_eq!((&a, a.clone()), (&b, b.clone()));
        assert!(format!("{a:?}").contains("abc"));
        b.push('d');
        b.as_mut().push('e');
        assert_eq!(b.as_str(), "abcde");
        assert!(Zeroizing::<String>::default().is_empty());
    }
}
