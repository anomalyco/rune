//! Objective-C wrappers for [`NSProcessInfo`], [`NSUserDefaults`],
//! [`NSBundle`], [`NSLocale`], [`NSDate`], and [`NSThread`].

use core::ffi::{c_double, c_int};

use crate::cf::NSString;
use crate::macros::{opt_ns_str, opt_ptr, responds_to};
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, NSInteger, NSUInteger, from_objc_bool, objc_bool};
use crate::{class, msg_send, sel};

use super::sys::{
    NSArray, NSBundle, NSDate, NSDictionary, NSLocale, NSProcessInfo, NSThread, NSURL,
    NSUserDefaults,
};
use super::types::{NSOperatingSystemVersion, NSProcessInfoThermalState, NSTimeInterval};

impl NSProcessInfo {
    /// Returns the retained shared `NSProcessInfo` for the current process.
    #[inline]
    pub fn process_info() -> Retained<Self> {
        let cls = class!(NSProcessInfo);
        // SAFETY: `+[NSProcessInfo processInfo]` returns a process singleton.
        let raw: *mut Self = unsafe { msg_send![cls, processInfo] };
        // SAFETY: Retains the singleton pointer.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSProcessInfo processInfo] returned NULL")
    }

    /// Returns the retained current process name.
    #[inline]
    pub fn process_name(&self) -> NSString {
        // SAFETY: `self` is a valid `NSProcessInfo`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), processName] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSProcessInfo.processName returned NULL")
    }

    /// Returns the POSIX process identifier (`pid_t`).
    #[inline]
    pub fn process_identifier(&self) -> c_int {
        // SAFETY: `self` is a valid `NSProcessInfo`.
        unsafe { msg_send![self.as_objc_ptr(), processIdentifier] }
    }

    /// Returns the human-readable OS version string (including build number).
    #[inline]
    pub fn operating_system_version_string(&self) -> NSString {
        // SAFETY: `self` is a valid `NSProcessInfo`.
        let raw: *const AnyObject =
            unsafe { msg_send![self.as_objc_ptr(), operatingSystemVersionString] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }
            .expect("NSProcessInfo.operatingSystemVersionString returned NULL")
    }

    /// Returns the structured OS semantic version.
    #[inline]
    pub fn operating_system_version(&self) -> NSOperatingSystemVersion {
        // SAFETY: `self` is a valid `NSProcessInfo`.
        unsafe { msg_send![self.as_objc_ptr(), operatingSystemVersion] }
    }

    /// Returns seconds elapsed since the system was last restarted.
    #[inline]
    pub fn system_uptime(&self) -> NSTimeInterval {
        // SAFETY: `self` is a valid `NSProcessInfo`.
        unsafe { msg_send![self.as_objc_ptr(), systemUptime] }
    }

    /// Returns the current thermal state, or [`NSProcessInfoThermalState::Nominal`]
    /// if the selector is unavailable.
    #[inline]
    pub fn thermal_state(&self) -> NSProcessInfoThermalState {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `NSProcessInfo`.
        if !unsafe { responds_to(obj, sel!(thermalState)) } {
            return NSProcessInfoThermalState::Nominal;
        }
        // SAFETY: Verified above that `obj` responds to `thermalState`.
        unsafe { msg_send![obj, thermalState] }
    }

    /// Returns `true` if Low Power Mode is enabled (macOS 12+ / iOS 9+;
    /// returns `false` if the selector is unavailable).
    #[inline]
    pub fn is_low_power_mode_enabled(&self) -> bool {
        let obj = self.as_objc_ptr();
        // SAFETY: `self` is a valid `NSProcessInfo`.
        if !unsafe { responds_to(obj, sel!(isLowPowerModeEnabled)) } {
            return false;
        }
        // SAFETY: Verified above that `obj` responds to `isLowPowerModeEnabled`.
        let ok: BOOL = unsafe { msg_send![obj, isLowPowerModeEnabled] };
        from_objc_bool(ok)
    }

    /// Returns the process environment variables dictionary (`NSDictionary<NSString, NSString>`).
    #[inline]
    pub fn environment(&self) -> Retained<NSDictionary> {
        // SAFETY: `self` is a valid `NSProcessInfo`.
        let raw: *mut NSDictionary = unsafe { msg_send![self.as_objc_ptr(), environment] };
        // SAFETY: Retains the returned dictionary.
        unsafe { Retained::retain_raw(raw) }.expect("NSProcessInfo.environment returned NULL")
    }

    /// Returns the process command-line arguments (`NSArray<NSString>`).
    #[inline]
    pub fn arguments(&self) -> Retained<NSArray> {
        // SAFETY: `self` is a valid `NSProcessInfo`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), arguments] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("NSProcessInfo.arguments returned NULL")
    }

    /// Returns the total number of processing cores.
    #[inline]
    pub fn processor_count(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `NSProcessInfo`.
        unsafe { msg_send![self.as_objc_ptr(), processorCount] }
    }

    /// Returns the number of active processing cores.
    #[inline]
    pub fn active_processor_count(&self) -> NSUInteger {
        // SAFETY: `self` is a valid `NSProcessInfo`.
        unsafe { msg_send![self.as_objc_ptr(), activeProcessorCount] }
    }

    /// Returns total physical memory in bytes.
    #[inline]
    pub fn physical_memory(&self) -> u64 {
        // SAFETY: `self` is a valid `NSProcessInfo`.
        unsafe { msg_send![self.as_objc_ptr(), physicalMemory] }
    }

    /// Returns the host name of the computer.
    #[inline]
    pub fn host_name(&self) -> NSString {
        // SAFETY: `self` is a valid `NSProcessInfo`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), hostName] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSProcessInfo.hostName returned NULL")
    }
}

impl NSUserDefaults {
    /// Returns the retained shared `NSUserDefaults` (`+[NSUserDefaults standardUserDefaults]`).
    #[inline]
    pub fn standard_user_defaults() -> Retained<Self> {
        let cls = class!(NSUserDefaults);
        // SAFETY: `+[NSUserDefaults standardUserDefaults]` returns a process singleton.
        let raw: *mut Self = unsafe { msg_send![cls, standardUserDefaults] };
        // SAFETY: Retains the singleton pointer.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSUserDefaults standardUserDefaults] returned NULL")
    }

    /// Creates a `NSUserDefaults` bound to the named suite (`initWithSuiteName:`).
    #[inline]
    pub fn with_suite_name(suite_name: Option<&NSString>) -> Option<Retained<Self>> {
        let cls = class!(NSUserDefaults);
        // SAFETY: `alloc` + `initWithSuiteName:` returns `+1` or null.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithSuiteName: opt_ns_str(suite_name)]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family when non-null.
        unsafe { Retained::from_retained(raw) }
    }

    /// Returns the retained object for `key`, or `None` if absent.
    #[inline]
    pub fn object_for_key(&self, key: &NSString) -> Option<Retained<AnyObject>> {
        // SAFETY: `self` and `key` are valid.
        let raw: *mut AnyObject =
            unsafe { msg_send![self.as_objc_ptr(), objectForKey: key.as_objc_ptr()] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the retained string value for `key`, or `None` if absent/not convertible.
    #[inline]
    pub fn string_for_key(&self, key: &NSString) -> Option<NSString> {
        // SAFETY: `self` and `key` are valid.
        let raw: *const AnyObject =
            unsafe { msg_send![self.as_objc_ptr(), stringForKey: key.as_objc_ptr()] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Returns the boolean value for `key` (`false` if absent).
    #[inline]
    pub fn bool_for_key(&self, key: &NSString) -> bool {
        // SAFETY: `self` and `key` are valid.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), boolForKey: key.as_objc_ptr()] };
        from_objc_bool(ok)
    }

    /// Returns the integer value for `key` (`0` if absent).
    #[inline]
    pub fn integer_for_key(&self, key: &NSString) -> NSInteger {
        // SAFETY: `self` and `key` are valid.
        unsafe { msg_send![self.as_objc_ptr(), integerForKey: key.as_objc_ptr()] }
    }

    /// Returns the double value for `key` (`0.0` if absent).
    #[inline]
    pub fn double_for_key(&self, key: &NSString) -> c_double {
        // SAFETY: `self` and `key` are valid.
        unsafe { msg_send![self.as_objc_ptr(), doubleForKey: key.as_objc_ptr()] }
    }

    /// Returns the retained array value for `key`, or `None` if absent/not an array.
    #[inline]
    pub fn array_for_key(&self, key: &NSString) -> Option<Retained<NSArray>> {
        // SAFETY: `self` and `key` are valid.
        let raw: *mut NSArray =
            unsafe { msg_send![self.as_objc_ptr(), arrayForKey: key.as_objc_ptr()] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the retained dictionary value for `key`, or `None` if absent/not a dictionary.
    #[inline]
    pub fn dictionary_for_key(&self, key: &NSString) -> Option<Retained<NSDictionary>> {
        // SAFETY: `self` and `key` are valid.
        let raw: *mut NSDictionary =
            unsafe { msg_send![self.as_objc_ptr(), dictionaryForKey: key.as_objc_ptr()] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Sets `value` for `key` (or removes `key` when `None`).
    ///
    /// # Safety
    ///
    /// If `value` is `Some`, it must be a valid property-list object (`NSData`,
    /// `NSString`, `NSNumber`, `NSDate`, `NSArray`, or `NSDictionary`).
    #[inline]
    pub unsafe fn set_object_for_key(&self, value: Option<&AnyObject>, key: &NSString) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setObject: opt_ptr(value),
                forKey: key.as_objc_ptr()
            ];
        }
    }

    /// Sets a boolean default for `key`.
    #[inline]
    pub fn set_bool_for_key(&self, value: bool, key: &NSString) {
        // SAFETY: `self` and `key` are valid.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setBool: objc_bool(value),
                forKey: key.as_objc_ptr()
            ];
        }
    }

    /// Sets an integer default for `key`.
    #[inline]
    pub fn set_integer_for_key(&self, value: NSInteger, key: &NSString) {
        // SAFETY: `self` and `key` are valid.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setInteger: value, forKey: key.as_objc_ptr()];
        }
    }

    /// Sets a double default for `key`.
    #[inline]
    pub fn set_double_for_key(&self, value: c_double, key: &NSString) {
        // SAFETY: `self` and `key` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDouble: value, forKey: key.as_objc_ptr()];
        }
    }

    /// Removes the stored value for `key`.
    #[inline]
    pub fn remove_object_for_key(&self, key: &NSString) {
        // SAFETY: `self` and `key` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeObjectForKey: key.as_objc_ptr()];
        }
    }

    /// Adds `registration_dictionary` to the registration domain.
    ///
    /// # Safety
    ///
    /// `registration_dictionary` must have `NSString` keys and valid
    /// property-list values.
    #[inline]
    pub unsafe fn register_defaults(&self, registration_dictionary: &NSDictionary) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), registerDefaults: registration_dictionary.as_ptr()];
        }
    }
}

impl NSBundle {
    /// Returns the retained main application bundle (`+[NSBundle mainBundle]`).
    #[inline]
    pub fn main_bundle() -> Retained<Self> {
        let cls = class!(NSBundle);
        // SAFETY: `+[NSBundle mainBundle]` returns a process singleton.
        let raw: *mut Self = unsafe { msg_send![cls, mainBundle] };
        // SAFETY: Retains the singleton pointer.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSBundle mainBundle] returned NULL")
    }

    /// Returns the bundle identifier, if set.
    #[inline]
    pub fn bundle_identifier(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSBundle`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), bundleIdentifier] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Returns the bundle's filesystem path.
    #[inline]
    pub fn bundle_path(&self) -> NSString {
        // SAFETY: `self` is a valid `NSBundle`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), bundlePath] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSBundle.bundlePath returned NULL")
    }

    /// Returns the bundle's resources directory path, if any.
    #[inline]
    pub fn resource_path(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `NSBundle`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), resourcePath] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Returns the bundle's file URL.
    #[inline]
    pub fn bundle_url(&self) -> Retained<NSURL> {
        // SAFETY: `self` is a valid `NSBundle`.
        let raw: *mut NSURL = unsafe { msg_send![self.as_objc_ptr(), bundleURL] };
        // SAFETY: Retains the returned `NSURL`.
        unsafe { Retained::retain_raw(raw) }.expect("NSBundle.bundleURL returned NULL")
    }

    /// Returns the bundle's resources directory URL, if any.
    #[inline]
    pub fn resource_url(&self) -> Option<Retained<NSURL>> {
        // SAFETY: `self` is a valid `NSBundle`.
        let raw: *mut NSURL = unsafe { msg_send![self.as_objc_ptr(), resourceURL] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the bundle's `Info.plist` dictionary, if any.
    #[inline]
    pub fn info_dictionary(&self) -> Option<Retained<NSDictionary>> {
        // SAFETY: `self` is a valid `NSBundle`.
        let raw: *mut NSDictionary = unsafe { msg_send![self.as_objc_ptr(), infoDictionary] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the value for `key` from the bundle's `Info.plist` (localized when available).
    #[inline]
    pub fn object_for_info_dictionary_key(&self, key: &NSString) -> Option<Retained<AnyObject>> {
        // SAFETY: `self` and `key` are valid.
        let raw: *mut AnyObject =
            unsafe { msg_send![self.as_objc_ptr(), objectForInfoDictionaryKey: key.as_objc_ptr()] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}

impl NSLocale {
    /// Returns the user's ordered preferred language tags (`NSArray<NSString>`).
    #[inline]
    pub fn preferred_languages() -> Retained<NSArray> {
        let cls = class!(NSLocale);
        // SAFETY: `+[NSLocale preferredLanguages]` returns an autoreleased array.
        let raw: *mut NSArray = unsafe { msg_send![cls, preferredLanguages] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSLocale preferredLanguages] returned NULL")
    }

    /// Returns the user's current locale.
    #[inline]
    pub fn current_locale() -> Retained<Self> {
        let cls = class!(NSLocale);
        // SAFETY: `+[NSLocale currentLocale]` returns an autoreleased locale.
        let raw: *mut Self = unsafe { msg_send![cls, currentLocale] };
        // SAFETY: Retains the returned locale.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSLocale currentLocale] returned NULL")
    }

    /// Returns a locale tracking live user region/language changes.
    #[inline]
    pub fn autoupdating_current_locale() -> Retained<Self> {
        let cls = class!(NSLocale);
        // SAFETY: `+[NSLocale autoupdatingCurrentLocale]` returns a shared locale.
        let raw: *mut Self = unsafe { msg_send![cls, autoupdatingCurrentLocale] };
        // SAFETY: Retains the returned locale.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSLocale autoupdatingCurrentLocale] returned NULL")
    }

    /// Returns the locale identifier string.
    #[inline]
    pub fn locale_identifier(&self) -> NSString {
        // SAFETY: `self` is a valid `NSLocale`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), localeIdentifier] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("NSLocale.localeIdentifier returned NULL")
    }
}

impl NSDate {
    /// Creates an `NSDate` set to the current date and time (`+[NSDate date]`).
    #[inline]
    pub fn now() -> Retained<Self> {
        let cls = class!(NSDate);
        // SAFETY: `+[NSDate date]` returns an autoreleased/tagged `NSDate`.
        let raw: *mut Self = unsafe { msg_send![cls, date] };
        // SAFETY: Retains the returned date.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSDate date] returned NULL")
    }

    /// Creates an `NSDate` offset by `seconds` from now (`dateWithTimeIntervalSinceNow:`).
    #[inline]
    pub fn with_time_interval_since_now(seconds: NSTimeInterval) -> Retained<Self> {
        let cls = class!(NSDate);
        // SAFETY: `+[NSDate dateWithTimeIntervalSinceNow:]` takes `f64`.
        let raw: *mut Self = unsafe { msg_send![cls, dateWithTimeIntervalSinceNow: seconds] };
        // SAFETY: Retains the returned date.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSDate dateWithTimeIntervalSinceNow:] returned NULL")
    }

    /// Creates an `NSDate` offset by `seconds` from 1970-01-01T00:00:00Z.
    #[inline]
    pub fn with_time_interval_since_1970(seconds: NSTimeInterval) -> Retained<Self> {
        let cls = class!(NSDate);
        // SAFETY: `+[NSDate dateWithTimeIntervalSince1970:]` takes `f64`.
        let raw: *mut Self = unsafe { msg_send![cls, dateWithTimeIntervalSince1970: seconds] };
        // SAFETY: Retains the returned date.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[NSDate dateWithTimeIntervalSince1970:] returned NULL")
    }

    /// Returns a date in the distant future.
    #[inline]
    pub fn distant_future() -> Retained<Self> {
        let cls = class!(NSDate);
        // SAFETY: `+[NSDate distantFuture]` returns a shared `NSDate`.
        let raw: *mut Self = unsafe { msg_send![cls, distantFuture] };
        // SAFETY: Retains the returned date.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSDate distantFuture] returned NULL")
    }

    /// Returns a date in the distant past.
    #[inline]
    pub fn distant_past() -> Retained<Self> {
        let cls = class!(NSDate);
        // SAFETY: `+[NSDate distantPast]` returns a shared `NSDate`.
        let raw: *mut Self = unsafe { msg_send![cls, distantPast] };
        // SAFETY: Retains the returned date.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSDate distantPast] returned NULL")
    }

    /// Returns seconds since 1970-01-01T00:00:00Z.
    #[inline]
    pub fn time_interval_since_1970(&self) -> NSTimeInterval {
        // SAFETY: `self` is a valid `NSDate`.
        unsafe { msg_send![self.as_objc_ptr(), timeIntervalSince1970] }
    }

    /// Returns seconds relative to now.
    #[inline]
    pub fn time_interval_since_now(&self) -> NSTimeInterval {
        // SAFETY: `self` is a valid `NSDate`.
        unsafe { msg_send![self.as_objc_ptr(), timeIntervalSinceNow] }
    }

    /// Returns seconds since 2001-01-01T00:00:00Z (Apple's reference date).
    #[inline]
    pub fn time_interval_since_reference_date(&self) -> NSTimeInterval {
        // SAFETY: `self` is a valid `NSDate`.
        unsafe { msg_send![self.as_objc_ptr(), timeIntervalSinceReferenceDate] }
    }
}

impl NSThread {
    /// Returns `true` if the calling thread is the main thread (`+[NSThread isMainThread]`).
    #[inline]
    pub fn is_main_thread() -> bool {
        let cls = class!(NSThread);
        // SAFETY: `+[NSThread isMainThread]` is safe to call from any thread.
        let ok: BOOL = unsafe { msg_send![cls, isMainThread] };
        from_objc_bool(ok)
    }

    /// Returns the retained `NSThread` representing the main thread.
    #[inline]
    pub fn main_thread() -> Retained<Self> {
        let cls = class!(NSThread);
        // SAFETY: `+[NSThread mainThread]` returns a process singleton.
        let raw: *mut Self = unsafe { msg_send![cls, mainThread] };
        // SAFETY: Retains the singleton pointer.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSThread mainThread] returned NULL")
    }

    /// Returns the retained `NSThread` representing the calling thread.
    #[inline]
    pub fn current_thread() -> Retained<Self> {
        let cls = class!(NSThread);
        // SAFETY: `+[NSThread currentThread]` returns the current thread's wrapper.
        let raw: *mut Self = unsafe { msg_send![cls, currentThread] };
        // SAFETY: Retains the returned thread object.
        unsafe { Retained::retain_raw(raw) }.expect("+[NSThread currentThread] returned NULL")
    }
}
