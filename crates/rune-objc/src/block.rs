//! Minimal Clang Block ABI (`Block_layout`, `Block_descriptor_1/2`) and
//! `block2`-style [`Block`], [`ConcreteBlock`], and [`RcBlock`] wrappers for
//! 0 to 4 arguments.
//!
//! Block runtime symbols (`_NSConcreteStackBlock`, `_NSConcreteMallocBlock`,
//! `_Block_copy`, `_Block_release`) are provided by Apple's `libSystem`
//! (re-exporting `libsystem_blocks`), which `std` already links on Apple
//! targets.

use core::ffi::{c_int, c_ulong, c_void};
use core::fmt;
use core::marker::PhantomData;
use core::mem::{self, ManuallyDrop};
use core::ops::Deref;
use core::ptr::{self, NonNull};

use crate::runtime::Opaque;

/// Block descriptor contains `copy_helper` and `dispose_helper` pointers.
pub const BLOCK_HAS_COPY_DISPOSE: c_int = 1 << 25;

/// Block captures C++ objects with constructors/destructors.
pub const BLOCK_HAS_CTOR: c_int = 1 << 26;

/// Block lives in static global storage and does not need copying.
pub const BLOCK_IS_GLOBAL: c_int = 1 << 28;

/// Block uses `sret` return convention (only meaningful with [`BLOCK_HAS_SIGNATURE`]).
pub const BLOCK_HAS_STRET: c_int = 1 << 29;

/// Block descriptor carries an Objective-C type-encoding signature string.
pub const BLOCK_HAS_SIGNATURE: c_int = 1 << 30;

/// Maximum closure alignment supported by Apple's `malloc`-backed `_Block_copy`.
const APPLE_MALLOC_ALIGN: usize = 16;

/// Untyped block invoke function pointer.
pub type BlockInvoke = unsafe extern "C-unwind" fn();

/// Opaque class `isa` storage for Clang block runtime globals (`void *[32]`).
#[repr(C)]
pub struct BlockClass {
    _priv: [*mut c_void; 32],
    _opaque: Opaque,
}

unsafe extern "C-unwind" {
    /// Class `isa` pointer for stack-allocated Objective-C blocks.
    pub static _NSConcreteStackBlock: BlockClass;
    /// Class `isa` pointer for heap-allocated (`_Block_copy`) Objective-C blocks.
    pub static _NSConcreteMallocBlock: BlockClass;
    /// Copies a stack block onto the heap, or retains an existing malloc block.
    ///
    /// Returns null on allocation failure.
    pub fn _Block_copy(block: *const c_void) -> *mut c_void;
    /// Decrements a malloc block's reference count and disposes it at zero.
    ///
    /// No-op for stack and global blocks.
    pub fn _Block_release(block: *const c_void);
}

/// Clang block ABI descriptor (`Block_descriptor_1` + optional `Block_descriptor_2`).
///
/// When [`BLOCK_HAS_COPY_DISPOSE`] is clear, the runtime only inspects
/// `reserved` and `size`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct BlockDescriptor {
    /// Reserved by the ABI; always `0`.
    pub reserved: c_ulong,
    /// Total byte size of the block literal struct (header plus captures).
    pub size: c_ulong,
    /// Invoked after `_Block_copy` copies a stack block to the heap.
    pub copy_helper: Option<unsafe extern "C-unwind" fn(dst: *mut c_void, src: *const c_void)>,
    /// Invoked when a heap block's retain count reaches zero.
    pub dispose_helper: Option<unsafe extern "C-unwind" fn(src: *mut c_void)>,
}

/// Fixed Clang block literal header (`struct Block_layout`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct BlockHeader {
    /// Block runtime class pointer (e.g. `&_NSConcreteStackBlock`).
    pub isa: *const BlockClass,
    /// ABI flags (and on Apple targets, the heap retain count in the low bits).
    pub flags: c_int,
    /// Reserved by the ABI; initialized to `0`.
    pub reserved: c_int,
    /// Entry point taking the block pointer as its hidden first parameter.
    pub invoke: Option<BlockInvoke>,
    /// Pointer to the block's static descriptor.
    pub descriptor: *const BlockDescriptor,
}

/// Type-erased, opaque Objective-C block matching `block2::Block<dyn Fn(...)>`.
///
/// Pointers and references to `Block<F>` are always thin single-word pointers
/// ABI-compatible with Objective-C block pointers (`^`), even when `F` is a
/// `dyn Fn(...)` trait object.
#[repr(C)]
pub struct Block<F: ?Sized> {
    _inner: [u8; 0],
    _header: PhantomData<BlockHeader>,
    _fn: PhantomData<F>,
    _opaque: Opaque,
}

impl<F: ?Sized> Block<F> {
    #[inline]
    fn header(&self) -> &BlockHeader {
        let ptr = ptr::from_ref(self).cast::<BlockHeader>();
        // SAFETY: Every valid `Block<F>` begins with an initialized `BlockHeader`.
        unsafe { &*ptr }
    }

    /// Returns a raw typed pointer to this block.
    #[inline]
    pub const fn as_ptr(&self) -> *mut Self {
        ptr::from_ref(self).cast_mut()
    }

    /// Returns a raw untyped pointer suitable for passing across FFI.
    #[inline]
    pub const fn as_raw(&self) -> *mut c_void {
        ptr::from_ref(self).cast_mut().cast::<c_void>()
    }

    /// Copies the block onto the heap (or retains an existing heap block) via
    /// `_Block_copy`.
    #[inline]
    pub fn copy(&self) -> RcBlock<F> {
        // SAFETY: `self` is a valid block whose lifetime is encoded in `F`.
        unsafe { RcBlock::copy(self.as_ptr()) }.unwrap_or_else(|| block_copy_oom())
    }

    /// Invokes the block with the given argument tuple.
    #[inline]
    pub fn call(&self, args: F::Args) -> F::Output
    where
        F: BlockFn,
    {
        let invoke = self
            .header()
            .invoke
            .expect("Objective-C block has a null invoke pointer");
        // SAFETY: `self` is a valid block matching `F`, and `F` is an `Fn`
        // safe to invoke through a shared reference.
        unsafe { F::__call(invoke, self.as_ptr(), args) }
    }
}

impl<F: ?Sized> fmt::Debug for Block<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Block")
            .field("ptr", &ptr::from_ref(self))
            .finish()
    }
}

/// Stack-allocated concrete Objective-C block storing a [`BlockHeader`] followed
/// by the captured Rust closure `C`.
///
/// Dereferences to [`Block<C::Dyn>`]. If an Objective-C callee copies a
/// `ConcreteBlock` created with [`ConcreteBlock::new`], `C::clone` runs inside
/// the descriptor's copy helper so the stack block and heap copy own distinct
/// closures.
#[repr(C)]
pub struct ConcreteBlock<'f, A, R, C> {
    _marker: PhantomData<dyn Fn(A) -> R + 'f>,
    header: BlockHeader,
    closure: C,
}

impl<A, R, C> ConcreteBlock<'_, A, R, C> {
    const DESCRIPTOR_BASIC: BlockDescriptor = BlockDescriptor {
        reserved: 0,
        size: mem::size_of::<Self>() as c_ulong,
        copy_helper: None,
        dispose_helper: None,
    };

    const DESCRIPTOR_MOVE_DROP: BlockDescriptor = BlockDescriptor {
        reserved: 0,
        size: mem::size_of::<Self>() as c_ulong,
        copy_helper: Some(Self::noop_copy),
        dispose_helper: Some(Self::dispose_closure),
    };

    unsafe extern "C-unwind" fn noop_copy(_dst: *mut c_void, _src: *const c_void) {
        // `_Block_copy` already `memmove`d the stack literal to `dst`, and
        // `RcBlock::new` wraps the stack literal in `ManuallyDrop`, so
        // ownership transfers directly without cloning.
    }

    unsafe extern "C-unwind" fn dispose_closure(block: *mut c_void) {
        let block = block.cast::<Self>();
        // SAFETY: `_Block_release` invokes `dispose_closure` once when the heap
        // block's retain count reaches zero; `closure` is still initialized.
        unsafe {
            let closure = &raw mut (*block).closure;
            ptr::drop_in_place(closure);
        }
    }

    #[inline]
    fn stack_isa() -> *const BlockClass {
        #[allow(unused_unsafe)]
        let isa = {
            // SAFETY: `_NSConcreteStackBlock` is a static class descriptor
            // exported by Apple's blocks runtime (`libSystem`).
            unsafe { &raw const _NSConcreteStackBlock }
        };
        isa
    }
}

impl<A, R, C: Clone> ConcreteBlock<'_, A, R, C> {
    const DESCRIPTOR_CLONE_DROP: BlockDescriptor = BlockDescriptor {
        reserved: 0,
        size: mem::size_of::<Self>() as c_ulong,
        copy_helper: Some(Self::clone_closure),
        dispose_helper: Some(Self::dispose_closure),
    };

    unsafe extern "C-unwind" fn clone_closure(dst: *mut c_void, src: *const c_void) {
        let dst = dst.cast::<Self>();
        let src = src.cast::<Self>();
        // SAFETY: `_Block_copy` allocates a distinct `dst` of `size_of::<Self>()`
        // bytes (16-byte aligned), `memmove`s `src` into it, and calls us to
        // establish an independent clone of `closure`. `ptr::write` overwrites
        // the bitwise copy without dropping it.
        unsafe {
            let dst_closure = &raw mut (*dst).closure;
            let src_closure = &*(&raw const (*src).closure);
            ptr::write(dst_closure, src_closure.clone());
        }
    }
}

impl<'f, A, R, C> ConcreteBlock<'f, A, R, C>
where
    C: IntoBlock<'f, A, R>,
{
    /// Constructs a stack block wrapping a `Clone` closure.
    ///
    /// If you have a non-`Clone` closure, use [`RcBlock::new`] instead.
    #[inline]
    pub fn new(closure: C) -> Self
    where
        C: Clone,
    {
        const {
            assert!(
                mem::align_of::<Self>() <= APPLE_MALLOC_ALIGN,
                "block closure alignment exceeds Apple's 16-byte malloc alignment",
            );
        }
        let descriptor: &'static BlockDescriptor = &Self::DESCRIPTOR_CLONE_DROP;
        Self {
            _marker: PhantomData,
            header: BlockHeader {
                isa: Self::stack_isa(),
                flags: BLOCK_HAS_COPY_DISPOSE,
                reserved: 0,
                invoke: Some(C::invoke_fn()),
                descriptor: ptr::from_ref(descriptor),
            },
            closure,
        }
    }

    /// Constructs a temporary stack block whose ownership will be moved once by
    /// `_Block_copy` inside [`RcBlock::new`].
    ///
    /// # Safety
    ///
    /// The caller must wrap the returned block in `ManuallyDrop`, call
    /// `_Block_copy` on it at most once, and drop the `ManuallyDrop` if and
    /// only if `_Block_copy` fails.
    #[inline]
    unsafe fn new_for_move(closure: C) -> Self {
        const {
            assert!(
                mem::align_of::<Self>() <= APPLE_MALLOC_ALIGN,
                "block closure alignment exceeds Apple's 16-byte malloc alignment",
            );
        }
        let (flags, descriptor): (c_int, &'static BlockDescriptor) = if mem::needs_drop::<C>() {
            (BLOCK_HAS_COPY_DISPOSE, &Self::DESCRIPTOR_MOVE_DROP)
        } else {
            (0, &Self::DESCRIPTOR_BASIC)
        };
        Self {
            _marker: PhantomData,
            header: BlockHeader {
                isa: Self::stack_isa(),
                flags,
                reserved: 0,
                invoke: Some(C::invoke_fn()),
                descriptor: ptr::from_ref(descriptor),
            },
            closure,
        }
    }

    /// Copies this stack block onto the heap as an [`RcBlock`].
    #[inline]
    pub fn copy(&self) -> RcBlock<C::Dyn> {
        (**self).copy()
    }

    /// Returns a raw pointer to this block as a type-erased [`Block`].
    #[inline]
    pub const fn as_ptr(&self) -> *mut Block<C::Dyn> {
        ptr::from_ref(self).cast_mut().cast::<Block<C::Dyn>>()
    }
}

impl<'f, A, R, C> Deref for ConcreteBlock<'f, A, R, C>
where
    C: IntoBlock<'f, A, R>,
{
    type Target = Block<C::Dyn>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        let ptr = ptr::from_ref(self).cast::<Block<C::Dyn>>();
        // SAFETY: `ConcreteBlock` is `#[repr(C)]` starting with `BlockHeader`
        // (the leading `PhantomData` is a 0-sized align-1 field), matching
        // `Block<C::Dyn>`'s layout invariant.
        unsafe { &*ptr }
    }
}

/// Reference-counted, heap-allocated Objective-C block.
///
/// Matches `block2::RcBlock<F>`: dereferences to [`Block<F>`], increments the
/// retain count on [`Clone`] via `_Block_copy`, and decrements it on [`Drop`]
/// via `_Block_release`.
#[repr(transparent)]
pub struct RcBlock<F: ?Sized> {
    ptr: NonNull<Block<F>>,
}

impl<F: ?Sized> RcBlock<F> {
    /// Moves `closure` into a new heap-allocated Objective-C block via
    /// `_Block_copy`.
    ///
    /// Unlike [`ConcreteBlock::new`], `closure` does not need to implement
    /// `Clone`.
    #[inline]
    pub fn new<'f, A, R, C>(closure: C) -> Self
    where
        C: IntoBlock<'f, A, R, Dyn = F>,
    {
        // SAFETY: `block` is held in `ManuallyDrop` and copied exactly once
        // below; on allocation failure we drop it directly.
        let mut block = ManuallyDrop::new(unsafe { ConcreteBlock::new_for_move(closure) });
        let ptr = ptr::from_mut(&mut *block).cast::<Block<F>>();
        // SAFETY: `ptr` points to a valid `ConcreteBlock` literal whose header
        // and descriptor transfer ownership of `closure` to the heap copy.
        let copied = unsafe { Self::copy(ptr) };
        match copied {
            Some(rc) => rc,
            None => {
                // SAFETY: `_Block_copy` returned null, so `closure` was not moved.
                unsafe { ManuallyDrop::drop(&mut block) };
                block_copy_oom()
            }
        }
    }

    /// Takes ownership of an existing `+1` retained heap block pointer.
    /// Returns `None` if `ptr` is null.
    ///
    /// # Safety
    ///
    /// If non-null, `ptr` must point to a valid block with `+1` ownership
    /// matching signature and lifetime `F`.
    #[inline]
    pub unsafe fn from_raw(ptr: *mut Block<F>) -> Option<Self> {
        NonNull::new(ptr).map(|ptr| Self { ptr })
    }

    /// Calls `_Block_copy` on `ptr` and takes ownership of the returned block.
    /// Returns `None` if `ptr` is null or allocation fails.
    ///
    /// # Safety
    ///
    /// If non-null, `ptr` must point to a valid block matching signature and
    /// lifetime `F`.
    #[inline]
    pub unsafe fn copy(ptr: *mut Block<F>) -> Option<Self> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `ptr` points to a valid Objective-C block.
        let copied = unsafe { _Block_copy(ptr.cast::<c_void>()) };
        NonNull::new(copied.cast::<Block<F>>()).map(|ptr| Self { ptr })
    }

    /// Returns the raw block pointer without altering its retain count.
    #[inline]
    pub const fn as_ptr(&self) -> *mut Block<F> {
        self.ptr.as_ptr()
    }

    /// Consumes this `RcBlock` without calling `_Block_release` and returns the
    /// raw pointer with its `+1` retain count intact.
    #[must_use]
    #[inline]
    pub fn into_raw(self) -> *mut Block<F> {
        let this = ManuallyDrop::new(self);
        this.ptr.as_ptr()
    }
}

impl<F: ?Sized> Clone for RcBlock<F> {
    #[inline]
    fn clone(&self) -> Self {
        // SAFETY: `self.ptr` points to a valid live heap block.
        unsafe { Self::copy(self.ptr.as_ptr()) }.unwrap_or_else(|| block_copy_oom())
    }
}

impl<F: ?Sized> Drop for RcBlock<F> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `self` owns a `+1` retain count on `self.ptr`.
        unsafe { _Block_release(self.ptr.as_ptr().cast::<c_void>()) };
    }
}

impl<F: ?Sized> Deref for RcBlock<F> {
    type Target = Block<F>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        // SAFETY: `self.ptr` points to a valid block alive for `&self`.
        unsafe { self.ptr.as_ref() }
    }
}

impl<F: ?Sized> fmt::Debug for RcBlock<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RcBlock").field(&self.ptr).finish()
    }
}

impl<F: ?Sized> fmt::Pointer for RcBlock<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Pointer::fmt(&self.ptr, f)
    }
}

#[cold]
#[inline(never)]
fn block_copy_oom() -> ! {
    panic!("_Block_copy returned NULL")
}

mod sealed {
    pub trait Sealed<A, R> {}
}

/// Sealed trait mapping `dyn Fn(...) -> R` signatures (0–4 arguments) to their
/// tuple argument type and Clang-ABI invoke trampoline.
///
/// # Safety
///
/// Sealed; implemented only by this crate for `dyn Fn(...) -> R` of 0 to 4
/// C-ABI-compatible arguments.
pub unsafe trait BlockFn: sealed::Sealed<Self::Args, Self::Output> {
    /// Argument tuple accepted by [`Block::call`].
    type Args;
    /// Return type of the block.
    type Output;

    /// Invokes `invoke` with `(block, ...args)`.
    ///
    /// # Safety
    ///
    /// `invoke` and `block` must come from a live block with signature `Self`.
    #[doc(hidden)]
    unsafe fn __call(invoke: BlockInvoke, block: *mut Block<Self>, args: Self::Args)
    -> Self::Output;
}

/// Sealed trait converting a Rust `Fn` closure (0–4 arguments) into a block's
/// `invoke` entry point and matching `dyn Fn` marker.
///
/// # Safety
///
/// Sealed; implemented only by this crate for `Fn(...) -> R` of 0 to 4
/// C-ABI-compatible arguments.
pub unsafe trait IntoBlock<'f, A, R>: sealed::Sealed<A, R> {
    /// Type-erased `dyn Fn(...) -> R + 'f` descriptor.
    type Dyn: ?Sized + BlockFn<Args = A, Output = R>;

    /// Returns the `"C-unwind"` invoke trampoline for `ConcreteBlock<'f, A, R, Self>`.
    #[doc(hidden)]
    fn invoke_fn() -> BlockInvoke;
}

macro_rules! impl_block_fn {
    ($($arg:ident : $ty:ident),*) => {
        impl<$($ty,)* R, C> sealed::Sealed<($($ty,)*), R> for C
        where
            C: ?Sized + Fn($($ty),*) -> R,
        {}

        // SAFETY: Transmutes the erased `BlockInvoke` pointer back to the exact
        // Clang block ABI `unsafe extern "C-unwind" fn(*mut Block<Self>, ...) -> R`.
        unsafe impl<$($ty,)* R> BlockFn for dyn Fn($($ty),*) -> R + '_ {
            type Args = ($($ty,)*);
            type Output = R;

            #[inline]
            unsafe fn __call(
                invoke: BlockInvoke,
                block: *mut Block<Self>,
                args: Self::Args,
            ) -> Self::Output {
                let ($($arg,)*) = args;
                // SAFETY: Caller guarantees `invoke` matches this block signature
                // and `block` is live for the call.
                unsafe {
                    let f: unsafe extern "C-unwind" fn(*mut Block<Self> $(, $ty)*) -> R =
                        mem::transmute::<
                            BlockInvoke,
                            unsafe extern "C-unwind" fn(*mut Block<Self> $(, $ty)*) -> R,
                        >(invoke);
                    f(block $(, $arg)*)
                }
            }
        }

        // SAFETY: Produces a `"C-unwind"` trampoline reading the closure stored
        // immediately after `BlockHeader` inside `ConcreteBlock`.
        unsafe impl<'f, $($ty,)* R, C> IntoBlock<'f, ($($ty,)*), R> for C
        where
            C: Fn($($ty),*) -> R + 'f,
        {
            type Dyn = dyn Fn($($ty),*) -> R + 'f;

            #[inline]
            fn invoke_fn() -> BlockInvoke {
                unsafe extern "C-unwind" fn invoke<'b, $($ty,)* R, C>(
                    block: *mut ConcreteBlock<'b, ($($ty,)*), R, C> $(, $arg: $ty)*
                ) -> R
                where
                    C: Fn($($ty),*) -> R + 'b,
                {
                    // SAFETY: The caller passes a live pointer to a `ConcreteBlock`
                    // whose `closure` field is initialized and safe to share.
                    let closure: &C = unsafe { &*(&raw const (*block).closure) };
                    closure($($arg),*)
                }

                // SAFETY: All thin `extern "C-unwind" fn` pointers share the same
                // size and alignment and are cast back to this exact signature
                // when invoked.
                unsafe {
                    mem::transmute::<
                        unsafe extern "C-unwind" fn(
                            *mut ConcreteBlock<'f, ($($ty,)*), R, C> $(, $ty)*
                        ) -> R,
                        BlockInvoke,
                    >(invoke)
                }
            }
        }
    };
}

impl_block_fn!();
impl_block_fn!(a0: A0);
impl_block_fn!(a0: A0, a1: A1);
impl_block_fn!(a0: A0, a1: A1, a2: A2);
impl_block_fn!(a0: A0, a1: A1, a2: A2, a3: A3);
