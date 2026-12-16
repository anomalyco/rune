//! Accessibility `NSString *` extern globals exported by `AppKit`.

#![allow(non_upper_case_globals)]

use crate::runtime::AnyObject;

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    pub static NSAccessibilityAnnouncementKey: *const AnyObject;
    pub static NSAccessibilityPriorityKey: *const AnyObject;

    pub static NSAccessibilityAnnouncementRequestedNotification: *const AnyObject;
    pub static NSAccessibilityFocusedUIElementChangedNotification: *const AnyObject;
    pub static NSAccessibilityRowCollapsedNotification: *const AnyObject;
    pub static NSAccessibilityRowExpandedNotification: *const AnyObject;
    pub static NSAccessibilitySelectedRowsChangedNotification: *const AnyObject;
    pub static NSAccessibilitySelectedTextChangedNotification: *const AnyObject;
    pub static NSAccessibilityTitleChangedNotification: *const AnyObject;
    pub static NSAccessibilityUIElementDestroyedNotification: *const AnyObject;
    pub static NSAccessibilityValueChangedNotification: *const AnyObject;

    pub static NSAccessibilityMarkedMisspelledTextAttribute: *const AnyObject;
    pub static NSAccessibilityMisspelledTextAttribute: *const AnyObject;

    pub static NSAccessibilityButtonRole: *const AnyObject;
    pub static NSAccessibilityCellRole: *const AnyObject;
    pub static NSAccessibilityCheckBoxRole: *const AnyObject;
    pub static NSAccessibilityColorWellRole: *const AnyObject;
    pub static NSAccessibilityComboBoxRole: *const AnyObject;
    pub static NSAccessibilityGroupRole: *const AnyObject;
    pub static NSAccessibilityImageRole: *const AnyObject;
    pub static NSAccessibilityIncrementorRole: *const AnyObject;
    pub static NSAccessibilityLevelIndicatorRole: *const AnyObject;
    pub static NSAccessibilityLinkRole: *const AnyObject;
    pub static NSAccessibilityListRole: *const AnyObject;
    pub static NSAccessibilityMenuBarRole: *const AnyObject;
    pub static NSAccessibilityMenuItemRole: *const AnyObject;
    pub static NSAccessibilityMenuRole: *const AnyObject;
    pub static NSAccessibilityOutlineRole: *const AnyObject;
    pub static NSAccessibilityPopUpButtonRole: *const AnyObject;
    pub static NSAccessibilityProgressIndicatorRole: *const AnyObject;
    pub static NSAccessibilityRadioButtonRole: *const AnyObject;
    pub static NSAccessibilityRadioGroupRole: *const AnyObject;
    pub static NSAccessibilityRowRole: *const AnyObject;
    pub static NSAccessibilityScrollAreaRole: *const AnyObject;
    pub static NSAccessibilityScrollBarRole: *const AnyObject;
    pub static NSAccessibilitySliderRole: *const AnyObject;
    pub static NSAccessibilitySplitterRole: *const AnyObject;
    pub static NSAccessibilityStaticTextRole: *const AnyObject;
    pub static NSAccessibilityTabGroupRole: *const AnyObject;
    pub static NSAccessibilityTableRole: *const AnyObject;
    pub static NSAccessibilityTextAreaRole: *const AnyObject;
    pub static NSAccessibilityTextFieldRole: *const AnyObject;
    pub static NSAccessibilityToolbarRole: *const AnyObject;
    pub static NSAccessibilityUnknownRole: *const AnyObject;
    pub static NSAccessibilityWindowRole: *const AnyObject;

    pub static NSAccessibilityDialogSubrole: *const AnyObject;
    pub static NSAccessibilityOutlineRowSubrole: *const AnyObject;
    pub static NSAccessibilitySearchFieldSubrole: *const AnyObject;
    pub static NSAccessibilitySecureTextFieldSubrole: *const AnyObject;
    pub static NSAccessibilitySwitchSubrole: *const AnyObject;
    pub static NSAccessibilityTabButtonSubrole: *const AnyObject;
    pub static NSAccessibilityToggleSubrole: *const AnyObject;
}
