//! Field reads, object construction and method calls on [`Env`].

use std::ptr;

use rune_core::android_ffi::{JNI_FALSE, JNI_TRUE, jbyte, jfieldID, jint, jmethodID, jsize, jvalue};

use super::{Env, LocalClass, LocalRef, args_ptr};

impl<'a> Env<'a> {
    /// Writes an instance `boolean` (`Z`) field on `obj`, returning `true` when no Java exception
    /// was thrown.
    ///
    /// # Safety
    /// `field` must be a valid instance field ID of type `Z` belonging to `obj`'s runtime class
    /// (or a superclass thereof).
    pub(in super::super) unsafe fn set_boolean_field(
        self,
        obj: &LocalRef<'a>,
        field: jfieldID,
        value: bool,
    ) -> bool {
        if field.is_null() {
            return false;
        }
        let Some(set) = self.table.SetBooleanField else {
            return false;
        };
        let raw = if value { JNI_TRUE } else { JNI_FALSE };
        // SAFETY: `self` is attached with no pending exception, `obj` is live, and `field` is a
        // matching instance `Z` field ID per caller contract.
        unsafe { set(self.as_ptr(), obj.obj(), field, raw) };
        !self.clear_exception()
    }

    /// Reads an instance `int` (`I`) field from `obj`.
    ///
    /// # Safety
    /// `field` must be a valid instance field ID of type `I` belonging to `obj`'s runtime class
    /// (or a superclass/interface thereof).
    pub(in super::super) unsafe fn get_int_field(
        self,
        obj: &LocalRef<'a>,
        field: jfieldID,
    ) -> Option<jint> {
        if field.is_null() {
            return None;
        }
        let get = self.table.GetIntField?;
        // SAFETY: `self` is attached with no pending exception, `obj` is live, and `field` is a
        // matching instance `I` field ID per caller contract.
        let val = unsafe { get(self.as_ptr(), obj.obj(), field) };
        self.ok(val)
    }

    /// Reads an instance object field from `obj`.
    ///
    /// # Safety
    /// `field` must be a valid object-typed instance field ID belonging to `obj`'s runtime class
    /// (or a superclass/interface thereof).
    pub(in super::super) unsafe fn get_object_field(
        self,
        obj: &LocalRef<'a>,
        field: jfieldID,
    ) -> Option<LocalRef<'a>> {
        if field.is_null() {
            return None;
        }
        let get = self.table.GetObjectField?;
        // SAFETY: `self` is attached with no pending exception, `obj` is live, `field` is a
        // matching object field ID per caller contract, and `GetObjectField` returns null or a
        // fresh local reference.
        unsafe { LocalRef::adopt_checked(self, get(self.as_ptr(), obj.obj(), field)) }
    }

    /// Reads a static `int` (`I`) field from `cls`.
    ///
    /// # Safety
    /// `field` must be a valid static field ID of type `I` belonging to `cls`.
    pub(in super::super) unsafe fn get_static_int_field(
        self,
        cls: &LocalClass<'a>,
        field: jfieldID,
    ) -> Option<jint> {
        if field.is_null() {
            return None;
        }
        let get = self.table.GetStaticIntField?;
        // SAFETY: `self` is attached with no pending exception, `cls` is live, and `field` is a
        // matching static `I` field ID per caller contract.
        let val = unsafe { get(self.as_ptr(), cls.as_raw(), field) };
        self.ok(val)
    }

    /// Allocates and constructs a new instance of `cls` using `ctor` (`<init>`).
    ///
    /// # Safety
    /// `ctor` must be a valid `<init>` `jmethodID` for `cls` whose parameter count and types match
    /// `args`, with every object `jvalue.l` in `args` null or a live JNI reference on this thread.
    pub(in super::super) unsafe fn new_object(
        self,
        cls: &LocalClass<'a>,
        ctor: jmethodID,
        args: &[jvalue],
    ) -> Option<LocalRef<'a>> {
        if ctor.is_null() {
            return None;
        }
        let create = self.table.NewObjectA?;
        // SAFETY: `self` is attached with no pending exception, `cls` is live, `ctor`/`args` match
        // per caller contract, and `NewObjectA` returns null or a fresh local reference.
        unsafe {
            LocalRef::adopt_checked(
                self,
                create(self.as_ptr(), cls.as_raw(), ctor, args_ptr(args)),
            )
        }
    }

    /// Calls an object-returning instance method on `obj`.
    ///
    /// # Safety
    /// `method` must be a valid object-returning instance `jmethodID` for `obj`'s class whose
    /// parameter count and types match `args`, with every object `jvalue.l` live or null.
    pub(in super::super) unsafe fn call_object_method(
        self,
        obj: &LocalRef<'a>,
        method: jmethodID,
        args: &[jvalue],
    ) -> Option<LocalRef<'a>> {
        if method.is_null() {
            return None;
        }
        let call = self.table.CallObjectMethodA?;
        // SAFETY: `self` is attached with no pending exception, `obj` is live, `method`/`args`
        // match per caller contract, and `CallObjectMethodA` returns null or a fresh local ref.
        unsafe {
            LocalRef::adopt_checked(self, call(self.as_ptr(), obj.obj(), method, args_ptr(args)))
        }
    }

    /// Calls an object-returning static method on `cls`.
    ///
    /// # Safety
    /// `method` must be a valid object-returning static `jmethodID` for `cls` whose parameter count
    /// and types match `args`, with every object `jvalue.l` live or null.
    pub(in super::super) unsafe fn call_static_object_method(
        self,
        cls: &LocalClass<'a>,
        method: jmethodID,
        args: &[jvalue],
    ) -> Option<LocalRef<'a>> {
        if method.is_null() {
            return None;
        }
        let call = self.table.CallStaticObjectMethodA?;
        // SAFETY: `self` is attached with no pending exception, `cls` is live, `method`/`args`
        // match per caller contract, and `CallStaticObjectMethodA` returns null or a fresh ref.
        unsafe {
            LocalRef::adopt_checked(
                self,
                call(self.as_ptr(), cls.as_raw(), method, args_ptr(args)),
            )
        }
    }

    /// Calls a `boolean`-returning instance method on `obj`.
    ///
    /// # Safety
    /// `method` must be a valid `Z`-returning instance `jmethodID` for `obj`'s class whose
    /// parameter count and types match `args`, with every object `jvalue.l` live or null.
    pub(in super::super) unsafe fn call_boolean_method(
        self,
        obj: &LocalRef<'a>,
        method: jmethodID,
        args: &[jvalue],
    ) -> Option<bool> {
        if method.is_null() {
            return None;
        }
        let call = self.table.CallBooleanMethodA?;
        // SAFETY: `self` is attached with no pending exception, `obj` is live, and `method`/`args`
        // match per caller contract.
        let ret = unsafe { call(self.as_ptr(), obj.obj(), method, args_ptr(args)) };
        self.ok(ret != JNI_FALSE)
    }

    /// Calls an `int`-returning instance method on `obj`.
    ///
    /// # Safety
    /// `method` must be a valid `I`-returning instance `jmethodID` for `obj`'s class whose
    /// parameter count and types match `args`, with every object `jvalue.l` live or null.
    pub(in super::super) unsafe fn call_int_method(
        self,
        obj: &LocalRef<'a>,
        method: jmethodID,
        args: &[jvalue],
    ) -> Option<jint> {
        if method.is_null() {
            return None;
        }
        let call = self.table.CallIntMethodA?;
        // SAFETY: `self` is attached with no pending exception, `obj` is live, and `method`/`args`
        // match per caller contract.
        let ret = unsafe { call(self.as_ptr(), obj.obj(), method, args_ptr(args)) };
        self.ok(ret)
    }

    /// Calls a `void` instance method on `obj`, returning `true` when no Java exception was thrown.
    ///
    /// # Safety
    /// `method` must be a valid `V`-returning instance `jmethodID` for `obj`'s class whose
    /// parameter count and types match `args`, with every object `jvalue.l` live or null.
    pub(in super::super) unsafe fn call_void_method(
        self,
        obj: &LocalRef<'a>,
        method: jmethodID,
        args: &[jvalue],
    ) -> bool {
        if method.is_null() {
            return false;
        }
        let Some(call) = self.table.CallVoidMethodA else {
            return false;
        };
        // SAFETY: `self` is attached with no pending exception, `obj` is live, and `method`/`args`
        // match per caller contract.
        unsafe { call(self.as_ptr(), obj.obj(), method, args_ptr(args)) };
        !self.clear_exception()
    }

    /// Calls a `void` instance method on `obj`, returning `Ok(())` when no Java exception was
    /// thrown, or `Err(exc)` with the cleared `jthrowable` (or `None` when `method` or
    /// `CallVoidMethodA` is null, or the throwable could not be captured).
    ///
    /// # Safety
    /// `method` must be a valid `V`-returning instance `jmethodID` for `obj`'s class whose
    /// parameter count and types match `args`, with every object `jvalue.l` live or null.
    pub(in super::super) unsafe fn call_void_method_result(
        self,
        obj: &LocalRef<'a>,
        method: jmethodID,
        args: &[jvalue],
    ) -> Result<(), Option<LocalRef<'a>>> {
        if method.is_null() {
            return Err(None);
        }
        let Some(call) = self.table.CallVoidMethodA else {
            return Err(None);
        };
        // SAFETY: `self` is attached with no pending exception, `obj` is live, and `method`/`args`
        // match per caller contract.
        unsafe { call(self.as_ptr(), obj.obj(), method, args_ptr(args)) };
        if self.has_pending_exception() {
            Err(self.take_exception())
        } else {
            Ok(())
        }
    }

    /// Calls a `void` static method on `cls`, returning `true` when no Java exception was thrown.
    ///
    /// # Safety
    /// `method` must be a valid `V`-returning static `jmethodID` for `cls` whose parameter count
    /// and types match `args`, with every object `jvalue.l` live or null.
    pub(in super::super) unsafe fn call_static_void_method(
        self,
        cls: &LocalClass<'a>,
        method: jmethodID,
        args: &[jvalue],
    ) -> bool {
        if method.is_null() {
            return false;
        }
        let Some(call) = self.table.CallStaticVoidMethodA else {
            return false;
        };
        // SAFETY: `self` is attached with no pending exception, `cls` is live, and `method`/`args`
        // match per caller contract.
        unsafe { call(self.as_ptr(), cls.as_raw(), method, args_ptr(args)) };
        !self.clear_exception()
    }

    /// Allocates a Java object array of length `len` and element class `element_cls`.
    ///
    /// # Safety
    /// If `initial` is `Some`, the referenced object must be assignable to `element_cls`.
    pub(in super::super) unsafe fn new_object_array(
        self,
        len: jsize,
        element_cls: &LocalClass<'a>,
        initial: Option<&LocalRef<'a>>,
    ) -> Option<LocalRef<'a>> {
        if len < 0 {
            return None;
        }
        let make = self.table.NewObjectArray?;
        let init_raw = initial.map_or(ptr::null_mut(), LocalRef::obj);
        // SAFETY: `self` is attached with no pending exception, `len >= 0`, `element_cls` is a
        // live class, `init_raw` is null or assignable to `element_cls` per caller contract, and
        // `NewObjectArray` returns null or a fresh local reference.
        unsafe {
            LocalRef::adopt_checked(
                self,
                make(self.as_ptr(), len, element_cls.as_raw(), init_raw),
            )
        }
    }

    /// Returns the length of a Java array object.
    ///
    /// # Safety
    /// `array` must refer to a Java array instance.
    pub(in super::super) unsafe fn get_array_length(self, array: &LocalRef<'a>) -> Option<jsize> {
        let get_len = self.table.GetArrayLength?;
        // SAFETY: `self` is attached with no pending exception and `array` is a Java array per
        // caller contract.
        let len = unsafe { get_len(self.as_ptr(), array.obj()) };
        self.ok(len)
    }

    /// Reads element `index` from a Java object array.
    ///
    /// # Safety
    /// `array` must refer to a Java object array instance (`Object[]`).
    pub(in super::super) unsafe fn get_object_array_element(
        self,
        array: &LocalRef<'a>,
        index: jsize,
    ) -> Option<LocalRef<'a>> {
        if index < 0 {
            return None;
        }
        let get = self.table.GetObjectArrayElement?;
        // SAFETY: `self` is attached with no pending exception, `array` is a Java object array
        // per caller contract, and `GetObjectArrayElement` checks bounds (throwing on OOB, which
        // `adopt_checked` clears).
        unsafe { LocalRef::adopt_checked(self, get(self.as_ptr(), array.obj(), index)) }
    }

    /// Allocates a Java `byte[]` (`jbyteArray`) populated with `bytes`.
    pub(in super::super) fn new_byte_array(self, bytes: &[u8]) -> Option<LocalRef<'a>> {
        let len = jsize::try_from(bytes.len()).ok()?;
        let make = self.table.NewByteArray?;
        // SAFETY: `self` is attached with no pending exception, `len >= 0`, and `NewByteArray`
        // returns null or a fresh `jbyteArray` local reference.
        let arr = unsafe { LocalRef::adopt_checked(self, make(self.as_ptr(), len)) }?;
        if !bytes.is_empty() {
            let set = self.table.SetByteArrayRegion?;
            // SAFETY: `arr` is a live `jbyteArray` of length `len`, and `bytes` is a live slice of
            // `len` bytes (`u8` and `jbyte` share identical size and alignment).
            unsafe { set(self.as_ptr(), arr.obj(), 0, len, bytes.as_ptr().cast::<jbyte>()) };
            if self.clear_exception() {
                return None;
            }
        }
        Some(arr)
    }
}
