//! Value structs, constants, enums, bitflags, and block aliases for `Foundation`.

#![allow(non_upper_case_globals)]

use core::ffi::c_double;
use core::ptr::NonNull;

use crate::block::Block;
use crate::runtime::{BOOL, CGFloat, NSInteger, NSUInteger};

use super::sys::{NSData, NSError, NSNotification, NSProgress, NSURL};

/// Sentinel index indicating an item was not found (`NSNotFound`).
pub const NSNotFound: NSInteger = NSInteger::MAX;

/// Time interval in seconds (`NSTimeInterval`).
pub type NSTimeInterval = c_double;

/// Objective-C string encoding tag (`NSStringEncoding`).
pub type NSStringEncoding = NSUInteger;

/// UTF-8 string encoding (`NSUTF8StringEncoding`).
pub const NSUTF8StringEncoding: NSStringEncoding = 4;

/// Inset distances from the edges of a rectangle (`NSEdgeInsets`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct NSEdgeInsets {
    pub top: CGFloat,
    pub left: CGFloat,
    pub bottom: CGFloat,
    pub right: CGFloat,
}

impl NSEdgeInsets {
    /// Creates a new edge-insets value.
    #[inline]
    pub const fn new(top: CGFloat, left: CGFloat, bottom: CGFloat, right: CGFloat) -> Self {
        Self {
            top,
            left,
            bottom,
            right,
        }
    }
}

/// Operating system semantic version (`NSOperatingSystemVersion`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[allow(non_snake_case)]
pub struct NSOperatingSystemVersion {
    pub majorVersion: NSInteger,
    pub minorVersion: NSInteger,
    pub patchVersion: NSInteger,
}

define_enum! {
    /// Edge of a rectangle (`NSRectEdge`).
    pub struct NSRectEdge(NSUInteger) {
        const MinX = 0;
        const MinY = 1;
        const MaxX = 2;
        const MaxY = 3;
        const NSMinXEdge = 0;
        const NSMinYEdge = 1;
        const NSMaxXEdge = 2;
        const NSMaxYEdge = 3;
    }
}

define_bitflags! {
    /// Options passed to `-[NSObject addObserver:forKeyPath:options:context:]`
    /// (`NSKeyValueObservingOptions`).
    pub struct NSKeyValueObservingOptions(NSUInteger) {
        const New = 0x01;
        const Old = 0x02;
        const Initial = 0x04;
        const Prior = 0x08;
    }
}

define_enum! {
    /// System thermal pressure level (`NSProcessInfoThermalState`).
    pub struct NSProcessInfoThermalState(NSInteger) {
        const Nominal = 0;
        const Fair = 1;
        const Serious = 2;
        const Critical = 3;
    }
}

define_bitflags! {
    /// Formatting options for `NSJSONSerialization` (`NSJSONWritingOptions`).
    pub struct NSJSONWritingOptions(NSUInteger) {
        const PrettyPrinted = 1 << 0;
        const SortedKeys = 1 << 1;
        const FragmentsAllowed = 1 << 2;
        const WithoutEscapingSlashes = 1 << 3;
    }
}

define_enum! {
    /// Error-handling policy for `NSCoder` / `NSKeyedUnarchiver`
    /// (`NSDecodingFailurePolicy`).
    pub struct NSDecodingFailurePolicy(NSInteger) {
        const RaiseException = 0;
        const SetErrorAndReturn = 1;
    }
}

define_enum! {
    /// Visibility scope for registered `NSItemProvider` representations
    /// (`NSItemProviderRepresentationVisibility`).
    pub struct NSItemProviderRepresentationVisibility(NSInteger) {
        const All = 0;
        const Team = 1;
        const Group = 2;
        const OwnProcess = 3;
    }
}

define_bitflags! {
    /// File-access options for `NSItemProvider` (`NSItemProviderFileOptions`).
    pub struct NSItemProviderFileOptions(NSInteger) {
        const OpenInPlace = 1;
    }
}

/// Observer block for `NSNotificationCenter::add_observer_for_name`.
pub type NSNotificationBlock = Block<dyn Fn(NonNull<NSNotification>) + 'static>;

/// Operation block for `NSOperationQueue::add_operation_with_block`.
pub type NSOperationBlock = Block<dyn Fn() + 'static>;

/// Completion block delivering data or an error from an `NSItemProvider`.
pub type NSItemProviderDataCompletion = Block<dyn Fn(*mut NSData, *mut NSError) + 'static>;

/// Load-handler block registered with `NSItemProvider::register_data_representation`.
pub type NSItemProviderDataLoadHandler =
    Block<dyn Fn(NonNull<NSItemProviderDataCompletion>) -> *mut NSProgress + 'static>;

/// Completion block delivering a file URL, open-in-place flag, or error from an `NSItemProvider`.
pub type NSItemProviderFileCompletion = Block<dyn Fn(*mut NSURL, BOOL, *mut NSError) + 'static>;

/// Load-handler block registered with `NSItemProvider::register_file_representation`.
pub type NSItemProviderFileLoadHandler =
    Block<dyn Fn(NonNull<NSItemProviderFileCompletion>) -> *mut NSProgress + 'static>;

/// Completion block delivering a temporary file URL or error to `NSItemProvider::load_file_representation`.
pub type NSItemProviderLoadFileCompletion = Block<dyn Fn(*mut NSURL, *mut NSError) + 'static>;
