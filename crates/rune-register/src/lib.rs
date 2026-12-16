//! Lists a feature adds itself to from its own file, so new scenes, stories and knob groups don't
//! all edit one central list. A list is a distributed slice of [`Part`]s: declare it once with
//! [`slice!`], add to it from any module with [`register!`], and read it with [`collect`], which
//! orders parts by module path so the result doesn't depend on link order.
//!
//! ```
//! use rune_register::{collect, register, slice};
//!
//! #[derive(Clone, Copy)]
//! pub struct Scene(&'static str);
//!
//! slice!(pub SCENES: Scene);
//!
//! mod chat {
//!     rune_register::register!(super::SCENES: super::Scene = [super::Scene("chat-1")]);
//! }
//!
//! # #[cfg(not(target_family = "wasm"))]
//! fn main() {
//!     let names: Vec<&str> = collect(&SCENES).iter().map(|s| s.0).collect();
//!     assert_eq!(names, ["chat-1"]);
//! }
//! # #[cfg(target_family = "wasm")]
//! # fn main() {}
//! ```
//!
//! # Targets
//!
//! Registration places a pointer-sized slot into a single shared linker section per target format
//! (`rune_reg1` on ELF, `set_rune_reg1` on illumos, `__DATA,__rune_reg1,regular,no_dead_strip` on
//! Mach-O, and `.rnrg1$a`..`.rnrg1$c` on PE/COFF). One fixed section name keeps Mach-O section
//! names within the 16-byte limit for arbitrarily long slice identifiers and avoids collisions
//! between slices declared in separate modules. Each slot points to an immutable static
//! `(slice, part)` descriptor matched to its declaring `Slice` by static address on first access
//! and cached in a `OnceLock`, with no pre-`main` constructors.
//!
//! That works on Linux, macOS, iOS, tvOS, Android, Windows, UEFI, FreeBSD, OpenBSD, Fuchsia,
//! illumos, PSP and bare-metal ELF (`target_os = "none"`). It does not work on `wasm32`.
//!
//! So on `target_family = "wasm"` the macros fall back to an empty list: [`slice!`] declares a
//! zero-length slice, and [`register!`] still type-checks its items but adds them nowhere, so
//! [`collect`] returns nothing. An app on the web that needs its lists must build them another
//! way there. Any other target stops the build with a compile error rather than silently returning
//! an empty list.
//!
//! A part is only collected if its crate is linked in, so a crate that only registers and is
//! never referenced must be used by name, for example `use my_crate as _;`.

#[cfg(not(target_family = "wasm"))]
use std::ops::Deref;
#[cfg(not(target_family = "wasm"))]
use std::sync::OnceLock;

/// One module's contribution to a list.
pub struct Part<T: 'static> {
    pub module: &'static str,
    pub items: &'static [T],
}

/// A distributed list of [`Part`]s declared by [`slice!`].
///
/// Dereferences to `[Part<T>]`, lazily filtering and caching this slice's entries from the shared
/// linker section on first access.
#[cfg(not(target_family = "wasm"))]
pub struct Slice<T: 'static> {
    cache: OnceLock<Box<[Part<T>]>>,
}

#[cfg(not(target_family = "wasm"))]
impl<T: 'static> Slice<T> {
    /// Returns every [`Part`] registered against this slice.
    #[allow(unsafe_code)]
    pub fn as_slice(&self) -> &[Part<T>] {
        self.cache.get_or_init(|| {
            let target = core::ptr::from_ref(self).cast::<()>();
            // SAFETY: `register!` only builds an `Entry` via `private::make_entry`, which pairs
            // `&'static Slice<T>` with `&'static Part<T>` for the same `T`. Each `Slice<T>` is a
            // non-zero-sized static containing `OnceLock` (interior mutability), so distinct
            // slices occupy distinct, non-merged addresses.
            unsafe { section::collect_for::<T>(target) }
        })
    }
}

#[cfg(not(target_family = "wasm"))]
impl<T: 'static> Deref for Slice<T> {
    type Target = [Part<T>];

    fn deref(&self) -> &[Part<T>] {
        self.as_slice()
    }
}

#[cfg(not(target_family = "wasm"))]
impl<T: 'static> AsRef<[Part<T>]> for Slice<T> {
    fn as_ref(&self) -> &[Part<T>] {
        self.as_slice()
    }
}

#[cfg(not(target_family = "wasm"))]
impl<'a, T: 'static> IntoIterator for &'a Slice<T> {
    type Item = &'a Part<T>;
    type IntoIter = core::slice::Iter<'a, Part<T>>;

    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

/// Every part's items: parts by module path, each part's items in its own order.
pub fn collect<T: Copy>(parts: &[Part<T>]) -> Vec<T> {
    let mut parts: Vec<&Part<T>> = parts.iter().collect();
    parts.sort_by_key(|p| p.module);
    let total: usize = parts.iter().map(|p| p.items.len()).sum();
    let mut out = Vec::with_capacity(total);
    for part in parts {
        out.extend_from_slice(part.items);
    }
    out
}

/// `own` with `more` folded in by name: an item named like one of `own` joins it, any other is new
/// and goes before `own`'s last item (the list's footer).
pub fn merge<T: Copy>(
    own: &[T],
    more: &[T],
    name: impl Fn(&T) -> &'static str,
    join: impl Fn(&mut T, &T),
) -> Vec<T> {
    let (last, own) = own
        .split_last()
        .map_or((None, own), |(l, rest)| (Some(*l), rest));
    let mut out = Vec::with_capacity(own.len() + more.len() + usize::from(last.is_some()));
    out.extend_from_slice(own);
    for m in more {
        // `m`'s name once, not once per item it is compared against.
        let key = name(m);
        match out.iter_mut().find(|o| name(o) == key) {
            Some(o) => join(o, m),
            None => out.push(*m),
        }
    }
    out.extend(last);
    out
}

/// Declares a list: `slice!(pub SCENES: Scene);` makes `SCENES` a slice of `Part<Scene>`.
#[macro_export]
macro_rules! slice {
    ($vis:vis $list:ident : $ty:ty) => {
        #[cfg(not(target_family = "wasm"))]
        $vis static $list: $crate::Slice<$ty> = $crate::private::new_slice();

        #[cfg(target_family = "wasm")]
        $vis static $list: [$crate::Part<$ty>; 0] = [];
    };
}

/// Adds this module's items to a list: `register!(LIST: Type = [item, …]);`.
#[macro_export]
macro_rules! register {
    ($list:path : $ty:ty = [$($item:expr),* $(,)?]) => {
        const _: () = {
            #[cfg_attr(target_family = "wasm", allow(dead_code))]
            static PART: $crate::Part<$ty> = $crate::Part {
                module: ::core::module_path!(),
                items: &[$($item),*],
            };

            #[cfg(not(target_family = "wasm"))]
            static ENTRY: $crate::private::Entry = $crate::private::make_entry(&$list, &PART);

            #[cfg(not(target_family = "wasm"))]
            #[allow(dead_code, unsafe_code)]
            #[used]
            #[cfg_attr(
                any(
                    target_os = "none",
                    target_os = "linux",
                    target_os = "android",
                    target_os = "fuchsia",
                    target_os = "psp",
                    target_os = "freebsd",
                    target_os = "openbsd",
                ),
                unsafe(link_section = "rune_reg1")
            )]
            #[cfg_attr(target_os = "illumos", unsafe(link_section = "set_rune_reg1"))]
            #[cfg_attr(
                any(target_os = "macos", target_os = "ios", target_os = "tvos"),
                unsafe(link_section = "__DATA,__rune_reg1,regular,no_dead_strip")
            )]
            #[cfg_attr(
                any(target_os = "windows", target_os = "uefi"),
                unsafe(link_section = ".rnrg1$b")
            )]
            static SLOT: $crate::private::Slot = $crate::private::Slot::new(&ENTRY);
        };
    };
}

#[doc(hidden)]
#[cfg(not(target_family = "wasm"))]
pub mod private {
    use std::sync::OnceLock;

    use crate::{Part, Slice};

    /// Immutable descriptor stored outside the linker section linking one `Part<T>` to the address
    /// of its declaring `Slice<T>`.
    #[repr(C)]
    pub struct Entry {
        pub(crate) slice: *const (),
        pub(crate) part: *const (),
    }

    // SAFETY: `Entry` is placed only in immutable `static` storage; `slice` is compared solely by
    // address and `part` points to an immutable `'static` `Part<T>` (whose `T: Sync` bound is
    // enforced by the `static PART` item emitted by `register!`).
    #[allow(unsafe_code)]
    unsafe impl Sync for Entry {}

    /// Pointer-sized linker-section slot pointing to an immutable `'static` `Entry`.
    #[derive(Clone, Copy)]
    #[repr(transparent)]
    pub struct Slot {
        pub(crate) entry: *const Entry,
    }

    // SAFETY: `Slot` is immutable once initialized and stores either null (sentinels) or the
    // address of an immutable `'static` `Entry`.
    #[allow(unsafe_code)]
    unsafe impl Sync for Slot {}

    impl Slot {
        pub const fn new(entry: &'static Entry) -> Self {
            Self {
                entry: core::ptr::from_ref(entry),
            }
        }
    }

    pub const fn new_slice<T: 'static>() -> Slice<T> {
        Slice {
            cache: OnceLock::new(),
        }
    }

    pub const fn make_entry<T: 'static>(slice: &'static Slice<T>, part: &'static Part<T>) -> Entry {
        Entry {
            slice: core::ptr::from_ref(slice).cast::<()>(),
            part: core::ptr::from_ref(part).cast::<()>(),
        }
    }
}

#[cfg(not(target_family = "wasm"))]
mod section {
    use crate::Part;
    use crate::private::{Entry, Slot};

    /// Collects all `Part<T>` entries whose recorded slice address matches `target`.
    ///
    /// # Safety
    ///
    /// Every `Entry` whose `slice` address equals `target` must store a `part` pointer referencing
    /// a valid `'static` `Part<T>`.
    #[allow(unsafe_code)]
    pub(super) unsafe fn collect_for<T: 'static>(target: *const ()) -> Box<[Part<T>]> {
        let mut out = Vec::new();
        for_each_entry(target, &mut |part_ptr| {
            // SAFETY: guaranteed by this function's safety contract.
            let part = unsafe { &*part_ptr.cast::<Part<T>>() };
            out.push(Part {
                module: part.module,
                items: part.items,
            });
        });
        out.into_boxed_slice()
    }

    #[inline(never)]
    #[allow(unsafe_code)]
    fn for_each_entry(target: *const (), push: &mut dyn FnMut(*const ())) {
        let (start, stop) = section_bounds();
        let mut ptr = core::hint::black_box(start);
        let stop_addr = core::hint::black_box(stop).addr();
        let step = core::mem::size_of::<Slot>();
        while ptr
            .addr()
            .checked_add(step)
            .is_some_and(|end| end <= stop_addr)
        {
            // SAFETY: `ptr` remains within `[start, stop)` of the linker-collected `Slot` section
            // and aligned to `align_of::<Slot>()` (each object contribution's alignment is a power
            // of two `>= align_of::<Slot>()`). `read_volatile` keeps the optimizer from assuming
            // `ptr` cannot step across separate static objects merged by the linker.
            let slot = unsafe { core::ptr::read_volatile(ptr) };
            if !slot.entry.is_null() {
                // SAFETY: every non-null `Slot` in the registration section was constructed by
                // `Slot::new` from an immutable `'static` `Entry`.
                let entry = unsafe { &*slot.entry };
                if core::ptr::eq(entry.slice, target) {
                    push(entry.part);
                }
            }
            ptr = ptr.wrapping_add(1);
        }
    }

    #[cfg(any(
        target_os = "none",
        target_os = "linux",
        target_os = "android",
        target_os = "fuchsia",
        target_os = "psp",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "illumos",
        target_os = "macos",
        target_os = "ios",
        target_os = "tvos",
    ))]
    #[allow(unsafe_code)]
    fn section_bounds() -> (*const Slot, *const Slot) {
        static EMPTY: Entry = Entry {
            slice: core::ptr::null(),
            part: core::ptr::null(),
        };

        // Match the immutable `Slot` type and relocation kind of registered entries so ELF
        // assemblers assign identical section flags in both PIC and non-PIC builds, and ensure the
        // section exists even when zero `register!` calls are linked.
        #[used]
        #[cfg_attr(
            any(
                target_os = "none",
                target_os = "linux",
                target_os = "android",
                target_os = "fuchsia",
                target_os = "psp",
                target_os = "freebsd",
                target_os = "openbsd",
            ),
            unsafe(link_section = "rune_reg1")
        )]
        #[cfg_attr(target_os = "illumos", unsafe(link_section = "set_rune_reg1"))]
        #[cfg_attr(
            any(target_os = "macos", target_os = "ios", target_os = "tvos"),
            unsafe(link_section = "__DATA,__rune_reg1,regular,no_dead_strip")
        )]
        static ANCHOR: Slot = Slot::new(&EMPTY);

        // SAFETY: linker-synthesized boundary symbols bracketing the registration section; only
        // their addresses are read, never any bytes at `START` or `STOP` directly.
        unsafe extern "Rust" {
            #[cfg_attr(
                any(
                    target_os = "none",
                    target_os = "linux",
                    target_os = "android",
                    target_os = "fuchsia",
                    target_os = "psp",
                    target_os = "freebsd",
                    target_os = "openbsd",
                ),
                link_name = "__start_rune_reg1"
            )]
            #[cfg_attr(target_os = "illumos", link_name = "__start_set_rune_reg1")]
            #[cfg_attr(
                any(target_os = "macos", target_os = "ios", target_os = "tvos"),
                link_name = "\x01section$start$__DATA$__rune_reg1"
            )]
            static START: [Slot; 0];

            #[cfg_attr(
                any(
                    target_os = "none",
                    target_os = "linux",
                    target_os = "android",
                    target_os = "fuchsia",
                    target_os = "psp",
                    target_os = "freebsd",
                    target_os = "openbsd",
                ),
                link_name = "__stop_rune_reg1"
            )]
            #[cfg_attr(target_os = "illumos", link_name = "__stop_set_rune_reg1")]
            #[cfg_attr(
                any(target_os = "macos", target_os = "ios", target_os = "tvos"),
                link_name = "\x01section$end$__DATA$__rune_reg1"
            )]
            static STOP: [Slot; 0];
        }

        // Reference `ANCHOR` directly so multi-CGU rlib extraction and linker GC keep it alongside
        // `section_bounds` even when the binary contains no `register!` calls.
        core::hint::black_box(&raw const ANCHOR);

        // SAFETY: taking raw addresses of linker-synthesized section boundary symbols performs no
        // memory access; `[START, STOP)` is walked with bounds checks in `for_each_entry`.
        unsafe {
            (
                (&raw const START).cast::<Slot>(),
                (&raw const STOP).cast::<Slot>(),
            )
        }
    }

    #[cfg(any(target_os = "windows", target_os = "uefi"))]
    #[allow(unsafe_code)]
    fn section_bounds() -> (*const Slot, *const Slot) {
        // Non-ZST pointer-sized sentinels avoid codegen quirks where zero-sized statics in custom
        // PE/COFF sections emit nonzero filler bytes. PE/COFF merges `$a`, `$b`, and `$c` in
        // lexicographical suffix order into `.rnrg1`; any inter-object zero padding between slots
        // is skipped as a null pointer in `for_each_entry`.
        #[used]
        #[unsafe(link_section = ".rnrg1$a")]
        static START: Slot = Slot {
            entry: core::ptr::null(),
        };

        #[used]
        #[unsafe(link_section = ".rnrg1$c")]
        static STOP: Slot = Slot {
            entry: core::ptr::null(),
        };

        ((&raw const START).wrapping_add(1), &raw const STOP)
    }

    #[cfg(not(any(
        target_os = "none",
        target_os = "linux",
        target_os = "android",
        target_os = "fuchsia",
        target_os = "psp",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "illumos",
        target_os = "macos",
        target_os = "ios",
        target_os = "tvos",
        target_os = "windows",
        target_os = "uefi",
    )))]
    compile_error!("rune-register is not implemented for this target platform");

    #[cfg(not(any(
        target_os = "none",
        target_os = "linux",
        target_os = "android",
        target_os = "fuchsia",
        target_os = "psp",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "illumos",
        target_os = "macos",
        target_os = "ios",
        target_os = "tvos",
        target_os = "windows",
        target_os = "uefi",
    )))]
    fn section_bounds() -> (*const Slot, *const Slot) {
        unreachable!()
    }
}

#[cfg(test)]
mod tests;
