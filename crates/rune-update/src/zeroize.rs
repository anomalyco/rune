//! Volatile zeroization for `rune-update` (local so `rune-core` stays optional for signing).

use core::ops::{Deref, DerefMut};
use core::sync::atomic::{Ordering, compiler_fence};
use core::{fmt, mem, ptr};

/// Overwrites a value with zeros using volatile stores so the compiler cannot elide the wipe.
pub trait Zeroize {
    /// Overwrites `self` (including spare capacity on heap buffers) with zeros.
    fn zeroize(&mut self);
}
#[allow(unsafe_code)]
fn wipe_val<T: Copy>(dst: &mut T, zero: T) {
    // SAFETY: `dst` is a valid, properly aligned, uniquely borrowed mutable reference.
    unsafe { ptr::write_volatile(ptr::from_mut(dst), zero) };
    compiler_fence(Ordering::SeqCst);
}
macro_rules! impl_prim {
    ($($t:ty => $z:expr),+ $(,)?) => {
        $(impl Zeroize for $t { #[inline] fn zeroize(&mut self) { wipe_val(self, $z); } })+
    };
}
impl_prim!(
    u8 => 0, u16 => 0, u32 => 0, u64 => 0, u128 => 0, usize => 0,
    i8 => 0, i16 => 0, i32 => 0, i64 => 0, i128 => 0, isize => 0, bool => false, char => '\0',
);
impl Zeroize for () {
    fn zeroize(&mut self) {}
}
impl<Z: Zeroize> Zeroize for [Z] {
    fn zeroize(&mut self) {
        self.iter_mut().for_each(Zeroize::zeroize);
    }
}
impl<Z: Zeroize, const N: usize> Zeroize for [Z; N] {
    fn zeroize(&mut self) {
        self.as_mut_slice().zeroize();
    }
}
impl<Z: Zeroize> Zeroize for Vec<Z> {
    #[allow(unsafe_code)]
    fn zeroize(&mut self) {
        self.as_mut_slice().zeroize();
        self.clear();
        let sp = self.spare_capacity_mut();
        // SAFETY: Any iteration implies `sp.len() > 0 && size_of::<Z>() > 0`, giving a valid
        // `<= isize::MAX` writable range in a live allocation without forming uninit references.
        unsafe {
            for i in 0..sp.len() * mem::size_of::<Z>() {
                ptr::write_volatile(sp.as_mut_ptr().cast::<u8>().add(i), 0);
            }
        }
        compiler_fence(Ordering::SeqCst);
    }
}
impl Zeroize for String {
    #[allow(unsafe_code)]
    fn zeroize(&mut self) {
        // SAFETY: `Vec::zeroize` ends with `clear()`, leaving the buffer empty (valid UTF-8).
        unsafe { self.as_mut_vec() }.zeroize();
    }
}
/// Zeroizes on drop, redacts [`fmt::Debug`], and wipes `self` before [`Clone::clone_from`].
#[repr(transparent)]
#[derive(Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Zeroizing<Z: Zeroize>(Z);
impl<Z: Zeroize> Zeroizing<Z> {
    /// Wraps `value` so it is zeroized when dropped.
    #[must_use]
    pub fn new(value: Z) -> Self {
        Self(value)
    }
}
impl<Z: Clone + Zeroize> Clone for Zeroizing<Z> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
    fn clone_from(&mut self, source: &Self) {
        self.0.zeroize();
        self.0.clone_from(&source.0);
    }
}
impl<Z: Zeroize> fmt::Debug for Zeroizing<Z> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Zeroizing").finish_non_exhaustive()
    }
}
impl<Z: Zeroize> Drop for Zeroizing<Z> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}
impl<Z: Zeroize> Deref for Zeroizing<Z> {
    type Target = Z;
    fn deref(&self) -> &Z {
        &self.0
    }
}
impl<Z: Zeroize> DerefMut for Zeroizing<Z> {
    fn deref_mut(&mut self) -> &mut Z {
        &mut self.0
    }
}
impl<T: ?Sized, Z: AsRef<T> + Zeroize> AsRef<T> for Zeroizing<Z> {
    fn as_ref(&self) -> &T {
        self.0.as_ref()
    }
}
impl<T: ?Sized, Z: AsMut<T> + Zeroize> AsMut<T> for Zeroizing<Z> {
    fn as_mut(&mut self) -> &mut T {
        self.0.as_mut()
    }
}
impl<Z: Zeroize> From<Z> for Zeroizing<Z> {
    fn from(value: Z) -> Self {
        Self(value)
    }
}
impl<Z: Zeroize> Zeroize for Zeroizing<Z> {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}
#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};
    #[derive(Clone)]
    struct Spy(Rc<Cell<usize>>);
    impl Zeroize for Spy {
        fn zeroize(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    #[test]
    fn wipes_and_redacts() {
        let (mut a, mut b, mut v, mut zst) = ([9u8; 32], [9u64; 8], vec![9u8; 40], vec![(); 4]);
        v.truncate(4);
        let mut s = Zeroizing::new(String::from("secret-seed-material-0123456789"));
        assert_eq!(format!("{s:?}"), "Zeroizing { .. }");
        let zs: [&mut dyn Zeroize; 4] = [&mut a, &mut b, &mut v, &mut zst];
        zs.into_iter().for_each(Zeroize::zeroize);
        s.clone_from(&Zeroizing::from(String::from("ok")));
        assert!(a == [0; 32] && b == [0; 8] && v.is_empty() && zst.is_empty() && *s == "ok");
        s.zeroize();
        // SAFETY: `v` and `s.0` spare bytes were just volatile-zeroed; `s.0` stays empty UTF-8.
        unsafe {
            let is_z = |x: &mem::MaybeUninit<u8>| ptr::read_volatile(x.as_ptr()) == 0;
            assert!(v.spare_capacity_mut().iter().all(is_z));
            assert!(s.is_empty() && s.0.as_mut_vec().spare_capacity_mut().iter().all(is_z));
        }
        let (h1, h2) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let mut d = Zeroizing::new(Spy(Rc::clone(&h1)));
        d.clone_from(&Zeroizing::new(Spy(Rc::clone(&h2))));
        let mid = (h1.get(), h2.get());
        drop(d);
        assert_eq!((mid, h1.get(), h2.get()), ((1, 1), 1, 2));
    }
}
