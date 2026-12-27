//! Non-accessibility `NSString *` extern globals exported by `AppKit`.

#![allow(non_upper_case_globals)]

use crate::runtime::AnyObject;

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    pub static NSAboutPanelOptionApplicationIcon: *const AnyObject;
    pub static NSAboutPanelOptionApplicationName: *const AnyObject;
    pub static NSAboutPanelOptionApplicationVersion: *const AnyObject;
    pub static NSAboutPanelOptionCredits: *const AnyObject;
    pub static NSAboutPanelOptionVersion: *const AnyObject;

    pub static NSAppearanceNameAqua: *const AnyObject;

    pub static NSCalibratedRGBColorSpace: *const AnyObject;
    pub static NSDeviceRGBColorSpace: *const AnyObject;

    pub static NSCharacterEncodingDocumentAttribute: *const AnyObject;
    pub static NSDocumentTypeDocumentAttribute: *const AnyObject;
    pub static NSFontAttributeName: *const AnyObject;
    pub static NSForegroundColorAttributeName: *const AnyObject;
    pub static NSHTMLTextDocumentType: *const AnyObject;

    pub static NSFontTextStyleBody: *const AnyObject;

    pub static NSPasteboardNameFind: *const AnyObject;
    pub static NSPasteboardTypeFileURL: *const AnyObject;
    pub static NSPasteboardTypeHTML: *const AnyObject;
    pub static NSPasteboardTypePNG: *const AnyObject;
    pub static NSPasteboardTypeRTF: *const AnyObject;
    pub static NSPasteboardTypeString: *const AnyObject;
    pub static NSPasteboardTypeTIFF: *const AnyObject;
    pub static NSPasteboardTypeURL: *const AnyObject;

    pub static NSPrintCopies: *const AnyObject;

    pub static NSApplicationDidChangeScreenParametersNotification: *const AnyObject;
    pub static NSMenuDidBeginTrackingNotification: *const AnyObject;
    pub static NSMenuDidEndTrackingNotification: *const AnyObject;
    pub static NSPreferredScrollerStyleDidChangeNotification: *const AnyObject;
    pub static NSViewFrameDidChangeNotification: *const AnyObject;
    pub static NSWindowDidChangeBackingPropertiesNotification: *const AnyObject;
    pub static NSWindowDidChangeScreenNotification: *const AnyObject;
    pub static NSWindowDidDeminiaturizeNotification: *const AnyObject;
    pub static NSWindowDidMiniaturizeNotification: *const AnyObject;
    pub static NSWindowDidResignKeyNotification: *const AnyObject;
    pub static NSWindowWillCloseNotification: *const AnyObject;
}
