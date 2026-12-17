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
//! between slices declared in separate modules. Each `Slice` is a `Copy` handle referencing a
//! dedicated `OnceLock` cache static; each slot points to an immutable static `(slice_slot, part)`
//! descriptor whose cache pointer is matched on first access and cached with no pre-`main`
//! constructors.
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
/// `Copy` handle that dereferences to `[Part<T>]`, lazily filtering and caching this slice's
/// entries from the shared linker section on first access.
#[cfg(not(target_family = "wasm"))]
#[repr(transparent)]
pub struct Slice<T: 'static> {
    cache: &'static OnceLock<Box<[Part<T>]>>,
}

#[cfg(not(target_family = "wasm"))]
impl<T: 'static> Copy for Slice<T> {}

#[cfg(not(target_family = "wasm"))]
impl<T: 'static> Clone for Slice<T> {
    fn clone(&self) -> Self {
        *self
    }
}

#[cfg(not(target_family = "wasm"))]
impl<T: 'static> Slice<T> {
    /// Returns every [`Part`] registered against this slice.
    #[allow(unsafe_code)]
    pub fn static_slice(self) -> &'static [Part<T>] {
        self.cache.get_or_init(|| {
            let target = core::ptr::from_ref(self.cache).cast::<()>();
            // SAFETY: `register!` only builds an `Entry` via `private::make_entry`, which pairs
            // `&'static Slice<T>` (holding this slice's `OnceLock` cache pointer) with
            // `&'static Part<T>` for the same `T`. Each `Cache<T>` is a non-zero-sized static with
            // interior mutability (`OnceLock`), so distinct `slice!` declarations have distinct,
            // non-merged cache addresses even under ICF.
            unsafe { section::collect_for::<T>(target) }
        })
    }

    /// Returns every [`Part`] registered against this slice.
    pub fn as_slice(&self) -> &'static [Part<T>] {
        self.static_slice()
    }
}

#[cfg(not(target_family = "wasm"))]
impl<T: 'static> Deref for Slice<T> {
    type Target = [Part<T>];

    fn deref(&self) -> &'static [Part<T>] {
        self.static_slice()
    }
}

#[cfg(not(target_family = "wasm"))]
impl<T: 'static> AsRef<[Part<T>]> for Slice<T> {
    fn as_ref(&self) -> &'static [Part<T>] {
        self.static_slice()
    }
}

#[cfg(not(target_family = "wasm"))]
impl<T: 'static> IntoIterator for Slice<T> {
    type Item = &'static Part<T>;
    type IntoIter = core::slice::Iter<'static, Part<T>>;

    fn into_iter(self) -> Self::IntoIter {
        self.static_slice().iter()
    }
}

#[cfg(not(target_family = "wasm"))]
impl<T: 'static> IntoIterator for &Slice<T> {
    type Item = &'static Part<T>;
    type IntoIter = core::slice::Iter<'static, Part<T>>;

    fn into_iter(self) -> Self::IntoIter {
        self.static_slice().iter()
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
    let (mut last, own) = own
        .split_last()
        .map_or((None, own), |(l, rest)| (Some(*l), rest));
    let mut out = Vec::with_capacity(own.len() + more.len() + usize::from(last.is_some()));
    out.extend_from_slice(own);
    for m in more {
        // `m`'s name once, not once per item it is compared against.
        let key = name(m);
        if let Some(o) = out.iter_mut().find(|o| name(o) == key) {
            join(o, m);
        } else if let Some(l) = last.as_mut()
            && name(l) == key
        {
            join(l, m);
        } else {
            out.push(*m);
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
        $vis static $list: $crate::Slice<$ty> = {
            static __RUNE_REGISTER_CACHE: $crate::private::Cache<$ty> =
                $crate::private::new_cache();
            $crate::private::new_slice(&__RUNE_REGISTER_CACHE)
        };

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
            static __RUNE_REGISTER_PART: $crate::Part<$ty> = $crate::Part {
                module: ::core::module_path!(),
                items: &[$($item),*],
            };

            #[cfg(not(target_family = "wasm"))]
            static __RUNE_REGISTER_ENTRY: $crate::private::Entry =
                $crate::private::make_entry(&$list, &__RUNE_REGISTER_PART);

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
            static __RUNE_REGISTER_SLOT: $crate::private::Slot =
                $crate::private::Slot::new(&__RUNE_REGISTER_ENTRY);
        };
    };
}

#[doc(hidden)]
#[cfg(not(target_family = "wasm"))]
pub mod private {
    use std::sync::OnceLock;

    use crate::{Part, Slice};

    /// Per-slice cache static backing a `Slice<T>` handle.
    pub type Cache<T> = OnceLock<Box<[Part<T>]>>;

    /// Immutable descriptor stored outside the linker section linking one `Part<T>` to its
    /// declaring `Slice<T>` static.
    ///
    /// `slice_slot` points to the `static Slice<T>` itself (which is `#[repr(transparent)]` over
    /// `&'static Cache<T>`) rather than reading `slice.cache` during const evaluation, so cross-crate
    /// registrations emit a single relocation against the public `Slice<T>` static.
    #[repr(C)]
    pub struct Entry {
        pub(crate) slice_slot: *const *const (),
        pub(crate) part: *const (),
    }

    // SAFETY: `Entry` is placed only in immutable `static` storage; `slice_slot` is either null
    // (for the internal anchor) or points to an immutable `'static` `Slice<T>`, and `part` points
    // to an immutable `'static` `Part<T>` (whose `T: Sync` bound is enforced by
    // `static __RUNE_REGISTER_PART`).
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

    pub const fn new_cache<T: 'static>() -> Cache<T> {
        OnceLock::new()
    }

    pub const fn new_slice<T: 'static>(cache: &'static Cache<T>) -> Slice<T> {
        Slice { cache }
    }

    pub const fn make_entry<T: 'static>(slice: &'static Slice<T>, part: &'static Part<T>) -> Entry {
        Entry {
            slice_slot: core::ptr::from_ref(slice).cast::<*const ()>(),
            part: core::ptr::from_ref(part).cast::<()>(),
        }
    }
}

#[cfg(not(target_family = "wasm"))]
mod section {
    use crate::Part;
    use crate::private::{Entry, Slot};

    /// Collects all `Part<T>` entries whose declaring slice's cache pointer matches `target`.
    ///
    /// # Safety
    ///
    /// Every `Entry` whose `*slice_slot` address equals `target` must store a `part` pointer
    /// referencing a valid `'static` `Part<T>`.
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
        let (start_addr, stop_addr) = section_bounds();
        let step = core::mem::size_of::<Slot>();
        let align = core::mem::align_of::<Slot>();
        assert!(
            start_addr <= stop_addr
                && start_addr % align == 0
                && (stop_addr - start_addr) % step == 0,
            "rune-register section bounds are misaligned or inverted",
        );

        let mut addr = start_addr;
        while addr < stop_addr {
            let slot_ptr: *const Slot = core::ptr::with_exposed_provenance(addr);
            // SAFETY: Rust's abstract machine does not natively model cross-TU linker-synthesized
            // sections, so `with_exposed_provenance` (the same contract relied on by `linkme`) is
            // used instead of offsetting `START`, avoiding single-allocation provenance UB when
            // reading distinct `Slot` statics. Every `Slot` in `[start_addr, stop_addr)` is
            // immutable, aligned to `align_of::<Slot>()`, `#[used]`, and `'static`, placed
            // contiguously in this dedicated section by the linker (with any PE/COFF inter-object
            // padding zeroed and skipped below as null). `read_volatile` prevents the optimizer
            // from folding away reads between `START` and `STOP`.
            let slot = unsafe { core::ptr::read_volatile(slot_ptr) };
            if !slot.entry.is_null() {
                // SAFETY: every non-null `Slot` was initialized by `Slot::new` with a real
                // `*const Entry` (retaining that `Entry` static's own provenance, not reconstructed
                // from `addr`) pointing to an immutable `'static` `Entry`.
                let entry = unsafe { &*slot.entry };
                if !entry.slice_slot.is_null() {
                    // SAFETY: `entry.slice_slot` was produced from `&'static Slice<T>`, and
                    // `Slice<T>` is `#[repr(transparent)]` over `&'static Cache<T>` (a thin
                    // pointer with the same layout and alignment as `*const ()`).
                    let entry_cache = unsafe { *entry.slice_slot };
                    if core::ptr::eq(entry_cache, target) {
                        push(entry.part);
                    }
                }
            }
            addr += step;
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
    fn section_bounds() -> (usize, usize) {
        static EMPTY: Entry = Entry {
            slice_slot: core::ptr::null(),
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
        // their addresses are exposed, never any bytes at `START` or `STOP` directly.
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

        let start_addr = core::hint::black_box((&raw const START).expose_provenance());
        let stop_addr = core::hint::black_box((&raw const STOP).expose_provenance());
        (start_addr, stop_addr)
    }

    #[cfg(any(target_os = "windows", target_os = "uefi"))]
    #[allow(unsafe_code)]
    fn section_bounds() -> (usize, usize) {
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

        let start_addr = core::hint::black_box((&raw const START).expose_provenance())
            .checked_add(core::mem::size_of::<Slot>())
            .expect("rune-register section start overflow");
        let stop_addr = core::hint::black_box((&raw const STOP).expose_provenance());
        (start_addr, stop_addr)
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
    fn section_bounds() -> (usize, usize) {
        unreachable!()
    }
}

#[cfg(test)]
mod tests;
