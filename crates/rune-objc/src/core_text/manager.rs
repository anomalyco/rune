//! Ergonomic [`CfRef`] wrappers over [`CTFontDescriptor`],
//! [`CTFontCollection`], and `CTFontManager`.

use core::ptr;

use crate::cf::{
    CFArray, CFData, CFDictionary, CFError, CFErrorRef, CFSet, CFString, CFStringRef, CFType,
    CFTypeID, CFURL, CfRef,
};
#[cfg(feature = "core-graphics")]
use crate::core_graphics::CGFont;
use crate::macros::opt_ptr;
use crate::runtime::CGFloat;

use super::sys::{
    CTFontCollection, CTFontCollectionCreateFromAvailableFonts,
    CTFontCollectionCreateMatchingFontDescriptors, CTFontCollectionCreateWithFontDescriptors,
    CTFontCollectionGetTypeID, CTFontDescriptor, CTFontDescriptorCopyAttribute,
    CTFontDescriptorCopyAttributes, CTFontDescriptorCreateCopyWithAttributes,
    CTFontDescriptorCreateMatchingFontDescriptor, CTFontDescriptorCreateMatchingFontDescriptors,
    CTFontDescriptorCreateWithAttributes, CTFontDescriptorCreateWithNameAndSize,
    CTFontDescriptorGetTypeID, CTFontManagerCopyAvailableFontFamilyNames,
    CTFontManagerCopyAvailablePostScriptNames, CTFontManagerCreateFontDescriptorsFromData,
    CTFontManagerCreateFontDescriptorsFromURL, CTFontManagerRegisterFontsForURL,
    CTFontManagerUnregisterFontsForURL,
};
#[cfg(feature = "core-graphics")]
use super::sys::{CTFontManagerRegisterGraphicsFont, CTFontManagerUnregisterGraphicsFont};
use super::types::CTFontManagerScope;

impl CTFontDescriptor {
    /// Returns the CoreFoundation runtime type ID for `CTFontDescriptor`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CTFontDescriptorGetTypeID() }
    }

    /// Creates a font descriptor from `name` and `size`.
    #[inline]
    pub fn with_name_and_size(name: &CFString, size: CGFloat) -> Option<CfRef<Self>> {
        // SAFETY: `name` is valid.
        let raw = unsafe { CTFontDescriptorCreateWithNameAndSize(ptr::from_ref(name), size) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a font descriptor from an attributes dictionary.
    ///
    /// # Safety
    ///
    /// `attributes` must contain valid `kCTFont*Attribute` keys and matching CF values.
    #[inline]
    pub unsafe fn with_attributes(attributes: &CFDictionary) -> Option<CfRef<Self>> {
        // SAFETY: Caller guarantees `attributes` entries are valid.
        let raw = unsafe { CTFontDescriptorCreateWithAttributes(ptr::from_ref(attributes)) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a copy of this descriptor with updated `attributes`.
    ///
    /// # Safety
    ///
    /// `attributes` must contain valid `kCTFont*Attribute` keys and matching CF values.
    #[inline]
    pub unsafe fn copy_with_attributes(&self, attributes: &CFDictionary) -> Option<CfRef<Self>> {
        // SAFETY: `self` is valid; caller guarantees `attributes` entries are valid.
        let raw = unsafe {
            CTFontDescriptorCreateCopyWithAttributes(ptr::from_ref(self), ptr::from_ref(attributes))
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Copies the descriptor's attributes dictionary.
    #[inline]
    pub fn copy_attributes(&self) -> Option<CfRef<CFDictionary>> {
        // SAFETY: `self` is valid.
        let raw = unsafe { CTFontDescriptorCopyAttributes(ptr::from_ref(self)) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Copies a single descriptor attribute by `kCTFont*Attribute` key.
    ///
    /// # Safety
    ///
    /// `attribute` must be a valid, non-null `CFStringRef`.
    #[inline]
    pub unsafe fn copy_attribute(&self, attribute: CFStringRef) -> Option<CfRef<CFType>> {
        // SAFETY: `self` is valid; caller guarantees `attribute` is valid.
        let raw = unsafe { CTFontDescriptorCopyAttribute(ptr::from_ref(self), attribute) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw.cast::<CFType>()) }
    }

    /// Returns all installed font descriptors matching `self` (`CFArray` of `CTFontDescriptor`).
    ///
    /// # Safety
    ///
    /// If `mandatory_attributes` is `Some`, every element in the `CFSet` must
    /// be a valid `CFString` font-descriptor attribute key (matching
    /// `CTFontDescriptorCreateMatchingFontDescriptors`).
    #[inline]
    pub unsafe fn matching_font_descriptors(
        &self,
        mandatory_attributes: Option<&CFSet>,
    ) -> Option<CfRef<CFArray>> {
        // SAFETY: `self` is valid; caller guarantees `mandatory_attributes` elements are `CFString`s.
        let raw = unsafe {
            CTFontDescriptorCreateMatchingFontDescriptors(
                ptr::from_ref(self),
                opt_ptr(mandatory_attributes),
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Returns the best matching installed font descriptor, if any.
    ///
    /// # Safety
    ///
    /// If `mandatory_attributes` is `Some`, every element in the `CFSet` must
    /// be a valid `CFString` font-descriptor attribute key (matching
    /// `CTFontDescriptorCreateMatchingFontDescriptor`).
    #[inline]
    pub unsafe fn matching_font_descriptor(
        &self,
        mandatory_attributes: Option<&CFSet>,
    ) -> Option<CfRef<Self>> {
        // SAFETY: `self` is valid; caller guarantees `mandatory_attributes` elements are `CFString`s.
        let raw = unsafe {
            CTFontDescriptorCreateMatchingFontDescriptor(
                ptr::from_ref(self),
                opt_ptr(mandatory_attributes),
            )
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }
}

impl CTFontCollection {
    /// Returns the CoreFoundation runtime type ID for `CTFontCollection`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CTFontCollectionGetTypeID() }
    }

    /// Creates a collection containing all available system fonts.
    ///
    /// # Safety
    ///
    /// If `options` is `Some`, it must contain valid `kCTFontCollection*Option` keys.
    #[inline]
    pub unsafe fn from_available_fonts(options: Option<&CFDictionary>) -> Option<CfRef<Self>> {
        // SAFETY: Caller validates `options`.
        let raw = unsafe { CTFontCollectionCreateFromAvailableFonts(opt_ptr(options)) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Creates a collection from query descriptors and optional options dictionary.
    ///
    /// # Safety
    ///
    /// `query_descriptors` must contain `CTFontDescriptor` elements and `options`
    /// must contain valid `kCTFontCollection*Option` entries.
    #[inline]
    pub unsafe fn with_font_descriptors(
        query_descriptors: Option<&CFArray>,
        options: Option<&CFDictionary>,
    ) -> Option<CfRef<Self>> {
        // SAFETY: Caller validates `query_descriptors` and `options`.
        let raw = unsafe {
            CTFontCollectionCreateWithFontDescriptors(opt_ptr(query_descriptors), opt_ptr(options))
        };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Returns the matching font descriptors (`CFArray` of `CTFontDescriptor`).
    #[inline]
    pub fn matching_font_descriptors(&self) -> Option<CfRef<CFArray>> {
        // SAFETY: `self` is valid.
        let raw = unsafe { CTFontCollectionCreateMatchingFontDescriptors(ptr::from_ref(self)) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }
}

/// Copies the list of available PostScript font names (`CFArray` of `CFString`).
#[inline]
pub fn copy_available_post_script_names() -> Option<CfRef<CFArray>> {
    // SAFETY: Always safe to call.
    let raw = unsafe { CTFontManagerCopyAvailablePostScriptNames() };
    // SAFETY: `raw` is `+1` retained per the Copy Rule.
    unsafe { CfRef::from_create_rule(raw) }
}

/// Copies the list of available font family names (`CFArray` of `CFString`).
#[inline]
pub fn copy_available_font_family_names() -> Option<CfRef<CFArray>> {
    // SAFETY: Always safe to call.
    let raw = unsafe { CTFontManagerCopyAvailableFontFamilyNames() };
    // SAFETY: `raw` is `+1` retained per the Copy Rule.
    unsafe { CfRef::from_create_rule(raw) }
}

/// Creates font descriptors from a font file `CFURL` (`CFArray` of `CTFontDescriptor`).
#[inline]
pub fn create_font_descriptors_from_url(file_url: &CFURL) -> Option<CfRef<CFArray>> {
    // SAFETY: `file_url` is a valid `CFURL`.
    let raw = unsafe { CTFontManagerCreateFontDescriptorsFromURL(ptr::from_ref(file_url)) };
    // SAFETY: `raw` is `+1` retained per the Create Rule.
    unsafe { CfRef::from_create_rule(raw) }
}

/// Creates font descriptors from in-memory font bytes (`CFArray` of `CTFontDescriptor`).
#[inline]
pub fn create_font_descriptors_from_data(data: &CFData) -> Option<CfRef<CFArray>> {
    // SAFETY: `data` is a valid `CFData`.
    let raw = unsafe { CTFontManagerCreateFontDescriptorsFromData(ptr::from_ref(data)) };
    // SAFETY: `raw` is `+1` retained per the Create Rule.
    unsafe { CfRef::from_create_rule(raw) }
}

/// Registers fonts at `font_url` in `scope` (`CTFontManagerRegisterFontsForURL`).
#[inline]
pub fn register_fonts_for_url(
    font_url: &CFURL,
    scope: CTFontManagerScope,
) -> Result<(), Option<CfRef<CFError>>> {
    let mut err: CFErrorRef = ptr::null();
    // SAFETY: `font_url` is valid; `err` is a writable out-pointer.
    if unsafe { CTFontManagerRegisterFontsForURL(ptr::from_ref(font_url), scope, &raw mut err) } {
        Ok(())
    } else {
        // SAFETY: `err` is `+1` retained per CoreFoundation's Create Rule when non-null.
        Err(unsafe { CfRef::from_create_rule(err) })
    }
}

/// Unregisters fonts at `font_url` from `scope` (`CTFontManagerUnregisterFontsForURL`).
#[inline]
pub fn unregister_fonts_for_url(
    font_url: &CFURL,
    scope: CTFontManagerScope,
) -> Result<(), Option<CfRef<CFError>>> {
    let mut err: CFErrorRef = ptr::null();
    // SAFETY: `font_url` is valid; `err` is a writable out-pointer.
    if unsafe { CTFontManagerUnregisterFontsForURL(ptr::from_ref(font_url), scope, &raw mut err) } {
        Ok(())
    } else {
        // SAFETY: `err` is `+1` retained per CoreFoundation's Create Rule when non-null.
        Err(unsafe { CfRef::from_create_rule(err) })
    }
}

/// Registers a `CGFont` with CoreText (requires `core-graphics`).
#[cfg(feature = "core-graphics")]
#[inline]
pub fn register_graphics_font(font: &CGFont) -> Result<(), Option<CfRef<CFError>>> {
    let mut err: CFErrorRef = ptr::null();
    // SAFETY: `font` is valid; `err` is a writable out-pointer.
    if unsafe { CTFontManagerRegisterGraphicsFont(ptr::from_ref(font), &raw mut err) } {
        Ok(())
    } else {
        // SAFETY: `err` is `+1` retained per CoreFoundation's Create Rule when non-null.
        Err(unsafe { CfRef::from_create_rule(err) })
    }
}

/// Unregisters a `CGFont` from CoreText (requires `core-graphics`).
#[cfg(feature = "core-graphics")]
#[inline]
pub fn unregister_graphics_font(font: &CGFont) -> Result<(), Option<CfRef<CFError>>> {
    let mut err: CFErrorRef = ptr::null();
    // SAFETY: `font` is valid; `err` is a writable out-pointer.
    if unsafe { CTFontManagerUnregisterGraphicsFont(ptr::from_ref(font), &raw mut err) } {
        Ok(())
    } else {
        // SAFETY: `err` is `+1` retained per CoreFoundation's Create Rule when non-null.
        Err(unsafe { CfRef::from_create_rule(err) })
    }
}
