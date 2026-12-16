//! Zero-dependency, minimal Objective-C runtime, Clang block ABI,
//! CoreFoundation, and opt-in Apple framework bindings (`Foundation`,
//! `CoreGraphics`, `CoreText`, `CoreVideo`, `CoreMedia`, `AVFoundation`,
//! `IOSurface`, `QuartzCore`, `Metal`, `AppKit`) for Apple targets.
//!
//! On non-Apple targets and `wasm32`, this crate compiles to an empty
//! `#![no_std]` crate. On 64-bit Apple targets (`aarch64` and `x86_64`), the
//! default feature set links only the system `objc` dynamic library and the
//! `CoreFoundation` framework (plus `libSystem`, already linked by `std`, for
//! the Clang block runtime symbols).
//!
//! Optional additive features link their corresponding Apple framework only
//! when enabled:
//!
//! - `foundation`: links `Foundation` and exposes [`foundation`].
//! - `core-graphics`: links `CoreGraphics` and exposes [`core_graphics`].
//! - `core-text`: links `CoreText` and exposes [`core_text`].
//! - `core-video`: links `CoreVideo` and exposes [`core_video`].
//! - `core-media`: links `CoreMedia` and exposes [`core_media`].
//! - `av-foundation`: links `AVFoundation` and exposes [`av_foundation`].
//! - `io-surface`: links `IOSurface` and exposes [`io_surface`].
//! - `quartz-core`: links `QuartzCore` and exposes [`quartz_core`].
//! - `metal`: links `Metal` and exposes [`metal`].
//! - `app-kit`: links `AppKit` and exposes `app_kit` (macOS-only).

#![cfg_attr(not(all(target_vendor = "apple", not(target_family = "wasm"))), no_std)]
#![cfg_attr(
    not(all(target_vendor = "apple", not(target_family = "wasm"))),
    forbid(unsafe_code)
)]
#![cfg_attr(
    all(target_vendor = "apple", not(target_family = "wasm")),
    allow(unsafe_code)
)]

#[cfg(all(
    target_vendor = "apple",
    not(target_family = "wasm"),
    any(
        feature = "foundation",
        feature = "core-graphics",
        feature = "core-text",
        feature = "core-video",
        feature = "core-media",
        feature = "av-foundation",
        feature = "io-surface",
        feature = "quartz-core",
        feature = "metal",
        all(target_os = "macos", feature = "app-kit"),
    )
))]
#[macro_use]
mod macros;

#[cfg(all(target_os = "macos", not(target_family = "wasm"), feature = "app-kit"))]
pub mod app_kit;
#[cfg(all(
    target_vendor = "apple",
    not(target_family = "wasm"),
    feature = "av-foundation"
))]
pub mod av_foundation;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub mod block;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub mod cf;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub mod class_builder;
#[cfg(all(
    target_vendor = "apple",
    not(target_family = "wasm"),
    feature = "core-graphics"
))]
pub mod core_graphics;
#[cfg(all(
    target_vendor = "apple",
    not(target_family = "wasm"),
    feature = "core-media"
))]
pub mod core_media;
#[cfg(all(
    target_vendor = "apple",
    not(target_family = "wasm"),
    feature = "core-text"
))]
pub mod core_text;
#[cfg(all(
    target_vendor = "apple",
    not(target_family = "wasm"),
    feature = "core-video"
))]
pub mod core_video;
#[cfg(all(
    target_vendor = "apple",
    not(target_family = "wasm"),
    feature = "foundation"
))]
pub mod foundation;
#[cfg(all(
    target_vendor = "apple",
    not(target_family = "wasm"),
    feature = "io-surface"
))]
pub mod io_surface;
#[cfg(all(
    target_vendor = "apple",
    not(target_family = "wasm"),
    feature = "metal"
))]
pub mod metal;
#[cfg(all(
    target_vendor = "apple",
    not(target_family = "wasm"),
    feature = "quartz-core"
))]
pub mod quartz_core;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub mod retained;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub mod runtime;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub mod sel;

#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use block::Block;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use block::BlockClass;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use block::BlockDescriptor;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use block::BlockFn;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use block::BlockHeader;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use block::ConcreteBlock;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use block::IntoBlock;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use block::RcBlock;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFAllocatorContext;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFArray;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFAttributedString;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFBoolean;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFData;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFDictionary;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFError;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFHashCode;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFIndex;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFNumber;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFNumberType;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFOptionFlags;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFRange;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFRunLoop;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFRunLoopRunResult;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFSet;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFString;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFType;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFTypeID;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFURL;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CFURLPathStyle;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::CfRef;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::NSString;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use cf::UniChar;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use class_builder::ClassBuilder;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use class_builder::ivar_offset;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use class_builder::ivar_ptr_mut;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use class_builder::register_once;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use retained::Retained;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use retained::Weak;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use retained::autoreleasepool;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::AnyObject;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::BOOL;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::CGAffineTransform;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::CGFloat;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::CGPoint;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::CGRect;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::CGSize;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::Class;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::Id;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::Imp;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::Ivar;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::Method;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::NIL;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::NO;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::NSInteger;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::NSPoint;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::NSRange;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::NSRect;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::NSSize;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::NSUInteger;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::ObjcObject;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::Protocol;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::Receiver;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::RefType;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::Sel;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::YES;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::from_objc_bool;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::objc_bool;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use runtime::objc_super;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use sel::lookup_class;
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
pub use sel::register_sel;

/// Sends an Objective-C message to `obj`, caching the selector in a `OnceLock`
/// and dispatching to the architecture-appropriate `objc_msgSend` entry point:
///
/// - On `aarch64`, every return type uses `objc_msgSend`.
/// - On `x86_64`, return types with `size_of::<Ret>() <= 16` (including `f32`
///   and `f64`, which return in `xmm0`) use `objc_msgSend`, while aggregates
///   with `size_of::<Ret>() > 16` use `objc_msgSend_stret`. (`objc_msgSend_fpret`
///   is only for x87 80-bit `long double`, which Rust does not expose.)
///   Packed unaligned structs with `size_of::<Ret>() <= 16` are not supported.
///
/// Supports zero-argument messages (`msg_send![obj, alloc]`) and comma-separated
/// keyword messages (`msg_send![obj, setValue: a, forKey: b]`) up to 12
/// arguments. The return type is inferred from the call site (e.g.
/// `let r: Ret = unsafe { msg_send![obj, sel: a, b: b] };`).
///
/// # Safety
///
/// Must be called inside an `unsafe` block. `obj` must be a valid Objective-C
/// object or class (or `nil` where permitted for the return type), the selector
/// must match the receiver's method signature, and every argument and the
/// return type must be ABI-compatible with that method.
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
#[macro_export]
macro_rules! msg_send {
    ($obj:expr, $sel:ident $(,)?) => {
        $crate::runtime::__send_msg($obj, $crate::sel!($sel), ())
    };
    ($obj:expr, $($sel:ident : $arg:expr),+ $(,)?) => {
        $crate::runtime::__send_msg($obj, $crate::sel!($($sel :)+), ($($arg,)+))
    };
}

/// Sends an Objective-C message to `super_class` with receiver `obj`, caching
/// the selector in a `OnceLock` and choosing `objc_msgSendSuper` or
/// `objc_msgSendSuper_stret` using the same ABI rules as [`msg_send!`].
///
/// # Safety
///
/// Must be called inside an `unsafe` block. `obj` must be a valid instance of a
/// subclass of `super_class`, `super_class` must be non-null, and the selector,
/// arguments, and return type must match the superclass method's ABI.
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
#[macro_export]
macro_rules! msg_send_super {
    ($obj:expr, $super_cls:expr, $sel:ident $(,)?) => {
        $crate::runtime::__send_msg_super($obj, $super_cls, $crate::sel!($sel), ())
    };
    ($obj:expr, $super_cls:expr, $($sel:ident : $arg:expr),+ $(,)?) => {
        $crate::runtime::__send_msg_super(
            $obj,
            $super_cls,
            $crate::sel!($($sel :)+),
            ($($arg,)+),
        )
    };
}
