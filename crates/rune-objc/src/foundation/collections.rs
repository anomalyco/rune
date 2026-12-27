//! Objective-C wrappers for `NSArray`, `NSMutableArray`, `NSDictionary`,
//! `NSMutableDictionary`, `NSSet`, and `NSMutableSet`.

use core::ptr;
use std::vec::Vec;

use crate::cf::NSString;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, NSUInteger, from_objc_bool};
use crate::{class, msg_send};

use super::sys::{NSArray, NSDictionary, NSMutableArray, NSMutableDictionary, NSMutableSet, NSSet};

impl NSArray {
    /// Creates an immutable `NSArray` retaining each object pointer in `objects`.
    ///
    /// # Safety
    ///
    /// Every pointer in `objects` must be a valid, non-null Objective-C object
    /// pointer (passing null causes `NSArray` to throw `NSInvalidArgumentException`).
    pub unsafe fn from_ptrs(objects: &[*const AnyObject]) -> Retained<Self> {
        let cls = class!(NSArray);
        let data = if objects.is_empty() {
            ptr::null()
        } else {
            objects.as_ptr()
        };
        let count: NSUInteger = objects.len();
        // SAFETY: `alloc` + `initWithObjects:count:` returns a `+1` instance; caller validates pointers.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithObjects: data, count: count]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSArray.initWithObjects:count: failed")
    }

    /// Returns the number of elements in the array.
    #[inline]
    pub fn count(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `NSArray`.
        unsafe { msg_send![self.as_objc_ptr(), count] }
    }

    /// Returns `true` if the array is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// Returns the retained element at `index`, or `None` if out of bounds.
    #[inline]
    pub fn object_at_index(&self, index: NSUInteger) -> Option<Retained<AnyObject>> {
        if index >= self.count() {
            return None;
        }
        // SAFETY: `self` is valid and `index < self.count()`.
        let raw: *mut AnyObject = unsafe { msg_send![self.as_objc_ptr(), objectAtIndex: index] };
        // SAFETY: Retains the returned object pointer.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Copies all elements into a `Vec` of retained [`AnyObject`] handles.
    pub fn to_vec(&self) -> Vec<Retained<AnyObject>> {
        let len = self.count();
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            if let Some(item) = self.object_at_index(i) {
                out.push(item);
            }
        }
        out
    }

    /// Returns `true` if `object` is present in the array.
    #[inline]
    pub fn contains_object(&self, object: &AnyObject) -> bool {
        // SAFETY: `self` and `object` are valid Objective-C objects.
        let ok: BOOL =
            unsafe { msg_send![self.as_objc_ptr(), containsObject: ptr::from_ref(object)] };
        from_objc_bool(ok)
    }
}

/// Upper bound passed to Foundation's `initWithCapacity:` hint.
///
/// Foundation raises an uncaught `NSInvalidArgumentException` for huge hints (e.g. `1 << 62`),
/// while mutable collections treat the value solely as an initial hint and grow dynamically.
const MAX_CAPACITY_HINT: NSUInteger = 1 << 24;

impl NSMutableArray {
    /// Creates an empty `NSMutableArray` with an initial capacity hint (clamped to avoid
    /// Foundation's oversized-capacity `NSInvalidArgumentException`).
    #[inline]
    pub fn with_capacity(capacity: NSUInteger) -> Retained<Self> {
        let cls = class!(NSMutableArray);
        // SAFETY: `alloc` + `initWithCapacity:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithCapacity: capacity.min(MAX_CAPACITY_HINT)]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSMutableArray.initWithCapacity: failed")
    }

    /// Appends `object` to the end of the array.
    #[inline]
    pub fn add_object(&self, object: &AnyObject) {
        // SAFETY: `self` is a valid `NSMutableArray` and `object` is non-null.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addObject: ptr::from_ref(object)];
        }
    }

    /// Inserts `object` at `index`.
    ///
    /// # Safety
    ///
    /// `index` must satisfy `index <= self.count()`; otherwise Foundation
    /// throws `NSRangeException`.
    #[inline]
    pub unsafe fn insert_object_at_index(&self, object: &AnyObject, index: NSUInteger) {
        // SAFETY: `self` and `object` are valid; caller guarantees `index <= count`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                insertObject: ptr::from_ref(object),
                atIndex: index
            ];
        }
    }

    /// Removes the object at `index`.
    ///
    /// # Safety
    ///
    /// `index` must satisfy `index < self.count()`; otherwise Foundation throws
    /// `NSRangeException`.
    #[inline]
    pub unsafe fn remove_object_at_index(&self, index: NSUInteger) {
        // SAFETY: `self` is valid; caller guarantees `index < count`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeObjectAtIndex: index];
        }
    }

    /// Removes the last element (no-op if empty).
    #[inline]
    pub fn remove_last_object(&self) {
        // SAFETY: `self` is a valid `NSMutableArray`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeLastObject];
        }
    }

    /// Removes all elements from the array.
    #[inline]
    pub fn remove_all_objects(&self) {
        // SAFETY: `self` is a valid `NSMutableArray`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeAllObjects];
        }
    }
}

impl NSDictionary {
    /// Creates an immutable `NSDictionary` from parallel `keys` and `values`
    /// pointer slices.
    ///
    /// # Panics
    ///
    /// Panics if `keys.len() != values.len()`.
    ///
    /// # Safety
    ///
    /// Every key and value pointer must be a valid, non-null Objective-C object
    /// pointer, and every key must conform to `NSCopying`.
    pub unsafe fn from_pairs(
        keys: &[*const AnyObject],
        values: &[*const AnyObject],
    ) -> Retained<Self> {
        assert_eq!(
            keys.len(),
            values.len(),
            "NSDictionary keys and values must have equal length"
        );
        let cls = class!(NSDictionary);
        let (k_ptr, v_ptr) = if keys.is_empty() {
            (ptr::null(), ptr::null())
        } else {
            (keys.as_ptr(), values.as_ptr())
        };
        let count: NSUInteger = keys.len();
        // SAFETY: `alloc` + `initWithObjects:forKeys:count:` returns a `+1` instance;
        // note objects come first, keys second.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithObjects: v_ptr, forKeys: k_ptr, count: count]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSDictionary.initWithObjects:forKeys:count: failed")
    }

    /// Returns the number of entries in the dictionary.
    #[inline]
    pub fn count(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `NSDictionary`.
        unsafe { msg_send![self.as_objc_ptr(), count] }
    }

    /// Returns `true` if the dictionary is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// Looks up the retained value associated with `key`, or `None` if absent.
    ///
    /// # Safety
    ///
    /// If non-null, `key` must be a valid Objective-C object pointer (commonly
    /// a Foundation string constant such as `NSKeyValueChangeNewKey`).
    #[inline]
    pub unsafe fn object_for_key(&self, key: *const AnyObject) -> Option<Retained<AnyObject>> {
        if key.is_null() {
            return None;
        }
        // SAFETY: `self` is valid; caller guarantees `key` is a valid Objective-C object.
        let raw: *mut AnyObject = unsafe { msg_send![self.as_objc_ptr(), objectForKey: key] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Looks up the retained value associated with string `key`.
    #[inline]
    pub fn object_for_str_key(&self, key: &NSString) -> Option<Retained<AnyObject>> {
        // SAFETY: `key` is a live toll-free bridged `NSString`.
        unsafe { self.object_for_key(key.as_objc_ptr()) }
    }

    /// Returns a retained array of all keys in the dictionary.
    #[inline]
    pub fn all_keys(&self) -> Retained<NSArray> {
        // SAFETY: `self` is a valid `NSDictionary`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), allKeys] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("NSDictionary.allKeys returned NULL")
    }

    /// Returns a retained array of all values in the dictionary.
    #[inline]
    pub fn all_values(&self) -> Retained<NSArray> {
        // SAFETY: `self` is a valid `NSDictionary`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), allValues] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("NSDictionary.allValues returned NULL")
    }
}

impl NSMutableDictionary {
    /// Creates an empty `NSMutableDictionary` with an initial capacity hint.
    #[inline]
    pub fn with_capacity(capacity: NSUInteger) -> Retained<Self> {
        let cls = class!(NSMutableDictionary);
        // SAFETY: `alloc` + `initWithCapacity:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithCapacity: capacity.min(MAX_CAPACITY_HINT)]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("NSMutableDictionary.initWithCapacity: failed")
    }

    /// Inserts or replaces `object` under `key`.
    ///
    /// # Safety
    ///
    /// `key` must be a valid, non-null Objective-C object conforming to `NSCopying`.
    #[inline]
    pub unsafe fn set_object_for_key(&self, object: &AnyObject, key: *const AnyObject) {
        // SAFETY: `self` and `object` are valid; caller validates `key`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setObject: ptr::from_ref(object), forKey: key];
        }
    }

    /// Inserts or replaces `object` under string `key`.
    #[inline]
    pub fn set_object_for_str_key(&self, object: &AnyObject, key: &NSString) {
        // SAFETY: `NSString` conforms to `NSCopying` and is non-null.
        unsafe { self.set_object_for_key(object, key.as_objc_ptr()) };
    }

    /// Removes the entry for `key`.
    ///
    /// # Safety
    ///
    /// `key` must be a valid, non-null Objective-C object pointer.
    #[inline]
    pub unsafe fn remove_object_for_key(&self, key: *const AnyObject) {
        // SAFETY: `self` is valid; caller validates `key`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeObjectForKey: key];
        }
    }

    /// Removes all entries from the dictionary.
    #[inline]
    pub fn remove_all_objects(&self) {
        // SAFETY: `self` is a valid `NSMutableDictionary`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeAllObjects];
        }
    }
}

impl NSSet {
    /// Returns the number of elements in the set.
    #[inline]
    pub fn count(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `NSSet`.
        unsafe { msg_send![self.as_objc_ptr(), count] }
    }

    /// Returns `true` if the set is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// Returns a retained `NSArray` containing every object in the set.
    #[inline]
    pub fn all_objects(&self) -> Retained<NSArray> {
        // SAFETY: `self` is a valid `NSSet`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), allObjects] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("NSSet.allObjects returned NULL")
    }

    /// Returns a retained arbitrary element from the set, or `None` if empty.
    #[inline]
    pub fn any_object(&self) -> Option<Retained<AnyObject>> {
        // SAFETY: `self` is a valid `NSSet`.
        let raw: *mut AnyObject = unsafe { msg_send![self.as_objc_ptr(), anyObject] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns `true` if `object` is a member of the set.
    #[inline]
    pub fn contains_object(&self, object: &AnyObject) -> bool {
        // SAFETY: `self` and `object` are valid Objective-C objects.
        let ok: BOOL =
            unsafe { msg_send![self.as_objc_ptr(), containsObject: ptr::from_ref(object)] };
        from_objc_bool(ok)
    }
}

impl NSMutableSet {
    /// Creates an empty `NSMutableSet` with an initial capacity hint.
    #[inline]
    pub fn with_capacity(capacity: NSUInteger) -> Retained<Self> {
        let cls = class!(NSMutableSet);
        // SAFETY: `alloc` + `initWithCapacity:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithCapacity: capacity.min(MAX_CAPACITY_HINT)]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("NSMutableSet.initWithCapacity: failed")
    }

    /// Inserts `object` into the set.
    #[inline]
    pub fn add_object(&self, object: &AnyObject) {
        // SAFETY: `self` is a valid `NSMutableSet` and `object` is non-null.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addObject: ptr::from_ref(object)];
        }
    }

    /// Removes `object` from the set if present.
    #[inline]
    pub fn remove_object(&self, object: &AnyObject) {
        // SAFETY: `self` is a valid `NSMutableSet` and `object` is non-null.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeObject: ptr::from_ref(object)];
        }
    }

    /// Removes all elements from the set.
    #[inline]
    pub fn remove_all_objects(&self) {
        // SAFETY: `self` is a valid `NSMutableSet`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeAllObjects];
        }
    }
}
