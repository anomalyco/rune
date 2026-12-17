//! `NS_OPTIONS` bitflag wrappers for `AppKit`.

use core::ffi::c_ulonglong;

use crate::runtime::NSUInteger;

use super::enums::NSEventType;

define_bitflags! {
    /// System UI presentation options (`NSApplicationPresentationOptions`).
    pub struct NSApplicationPresentationOptions(NSUInteger) {
        const Default = 0;
        const AutoHideDock = 1 << 0;
        const HideDock = 1 << 1;
        const AutoHideMenuBar = 1 << 2;
        const HideMenuBar = 1 << 3;
        const DisableAppleMenu = 1 << 4;
        const DisableProcessSwitching = 1 << 5;
        const DisableForceQuit = 1 << 6;
        const DisableSessionTermination = 1 << 7;
        const DisableHideApplication = 1 << 8;
        const DisableMenuBarTransparency = 1 << 9;
        const FullScreen = 1 << 10;
        const AutoHideToolbar = 1 << 11;
        const DisableCursorLocationAssistance = 1 << 12;
    }
}

define_bitflags! {
    /// Autoresizing behavior mask for `NSView` (`NSAutoresizingMaskOptions`).
    pub struct NSAutoresizingMaskOptions(NSUInteger) {
        const ViewNotSizable = 0;
        const ViewMinXMargin = 1;
        const ViewWidthSizable = 2;
        const ViewMaxXMargin = 4;
        const ViewMinYMargin = 8;
        const ViewHeightSizable = 16;
        const ViewMaxYMargin = 32;
    }
}

define_bitflags! {
    /// Pixel format options for `NSBitmapImageRep` (`NSBitmapFormat`).
    pub struct NSBitmapFormat(NSUInteger) {
        const AlphaFirst = 1 << 0;
        const AlphaNonpremultiplied = 1 << 1;
        const FloatingPointSamples = 1 << 2;
        const SixteenBitLittleEndian = 1 << 8;
        const ThirtyTwoBitLittleEndian = 1 << 9;
        const SixteenBitBigEndian = 1 << 10;
        const ThirtyTwoBitBigEndian = 1 << 11;
    }
}

define_bitflags! {
    /// Allowed resize directions for `NSCursor` frame-resize cursors (`NSCursorFrameResizeDirections`).
    pub struct NSCursorFrameResizeDirections(NSUInteger) {
        const Inward = 1 << 0;
        const Outward = 1 << 1;
        const All = (1 << 0) | (1 << 1);
    }
}

define_bitflags! {
    /// Drag-and-drop operation mask (`NSDragOperation`).
    pub struct NSDragOperation(NSUInteger) {
        const None = 0;
        const Copy = 1;
        const Link = 2;
        const Generic = 4;
        const Private = 8;
        const Move = 16;
        const Delete = 32;
        const Every = NSUInteger::MAX;
        const All_Obsolete = 15;
        const All = 15;
    }
}

define_bitflags! {
    /// Bitmask of `NSEventType` values (`NSEventMask`).
    pub struct NSEventMask(c_ulonglong) {
        const LeftMouseDown = 1 << NSEventType::LeftMouseDown.0;
        const LeftMouseUp = 1 << NSEventType::LeftMouseUp.0;
        const RightMouseDown = 1 << NSEventType::RightMouseDown.0;
        const RightMouseUp = 1 << NSEventType::RightMouseUp.0;
        const MouseMoved = 1 << NSEventType::MouseMoved.0;
        const LeftMouseDragged = 1 << NSEventType::LeftMouseDragged.0;
        const RightMouseDragged = 1 << NSEventType::RightMouseDragged.0;
        const MouseEntered = 1 << NSEventType::MouseEntered.0;
        const MouseExited = 1 << NSEventType::MouseExited.0;
        const KeyDown = 1 << NSEventType::KeyDown.0;
        const KeyUp = 1 << NSEventType::KeyUp.0;
        const FlagsChanged = 1 << NSEventType::FlagsChanged.0;
        const AppKitDefined = 1 << NSEventType::AppKitDefined.0;
        const SystemDefined = 1 << NSEventType::SystemDefined.0;
        const ApplicationDefined = 1 << NSEventType::ApplicationDefined.0;
        const Periodic = 1 << NSEventType::Periodic.0;
        const CursorUpdate = 1 << NSEventType::CursorUpdate.0;
        const Rotate = 1 << NSEventType::Rotate.0;
        const BeginGesture = 1 << NSEventType::BeginGesture.0;
        const EndGesture = 1 << NSEventType::EndGesture.0;
        const ScrollWheel = 1 << NSEventType::ScrollWheel.0;
        const TabletPoint = 1 << NSEventType::TabletPoint.0;
        const TabletProximity = 1 << NSEventType::TabletProximity.0;
        const OtherMouseDown = 1 << NSEventType::OtherMouseDown.0;
        const OtherMouseUp = 1 << NSEventType::OtherMouseUp.0;
        const OtherMouseDragged = 1 << NSEventType::OtherMouseDragged.0;
        const Gesture = 1 << NSEventType::Gesture.0;
        const Magnify = 1 << NSEventType::Magnify.0;
        const Swipe = 1 << NSEventType::Swipe.0;
        const SmartMagnify = 1 << NSEventType::SmartMagnify.0;
        const QuickLook = 1 << NSEventType::QuickLook.0;
        const Pressure = 1 << NSEventType::Pressure.0;
        const DirectTouch = 1 << NSEventType::DirectTouch.0;
        const ChangeMode = 1 << NSEventType::ChangeMode.0;
        const MouseCancelled = 1 << NSEventType::MouseCancelled.0;
        const Any = c_ulonglong::MAX;
    }
}

impl NSEventMask {
    /// Builds a single-bit event mask from `ty` (`NSEventMaskFromType`).
    #[inline]
    pub const fn from_type(ty: NSEventType) -> Self {
        Self(1 << ty.0)
    }
}

define_bitflags! {
    /// Keyboard modifier flags on `NSEvent` and `NSMenuItem` (`NSEventModifierFlags`).
    pub struct NSEventModifierFlags(NSUInteger) {
        const CapsLock = 1 << 16;
        const Shift = 1 << 17;
        const Control = 1 << 18;
        const Option = 1 << 19;
        const Command = 1 << 20;
        const NumericPad = 1 << 21;
        const Help = 1 << 22;
        const Function = 1 << 23;
        const DeviceIndependentFlagsMask = 0xffff_0000;
    }
}

define_bitflags! {
    /// Gesture / scroll phase flags on `NSEvent` (`NSEventPhase`).
    pub struct NSEventPhase(NSUInteger) {
        const None = 0;
        const Began = 1 << 0;
        const Stationary = 1 << 1;
        const Changed = 1 << 2;
        const Ended = 1 << 3;
        const Cancelled = 1 << 4;
        const MayBegin = 1 << 5;
    }
}

define_bitflags! {
    /// Options configuring an `NSTrackingArea` (`NSTrackingAreaOptions`).
    pub struct NSTrackingAreaOptions(NSUInteger) {
        const MouseEnteredAndExited = 0x01;
        const MouseMoved = 0x02;
        const CursorUpdate = 0x04;
        const ActiveWhenFirstResponder = 0x10;
        const ActiveInKeyWindow = 0x20;
        const ActiveInActiveApp = 0x40;
        const ActiveAlways = 0x80;
        const AssumeInside = 0x100;
        const InVisibleRect = 0x200;
        const EnabledDuringMouseDrag = 0x400;
    }
}

define_bitflags! {
    /// Spaces, Exposé, and full-screen behavior flags for `NSWindow` (`NSWindowCollectionBehavior`).
    pub struct NSWindowCollectionBehavior(NSUInteger) {
        const Default = 0;
        const CanJoinAllSpaces = 1 << 0;
        const MoveToActiveSpace = 1 << 1;
        const Managed = 1 << 2;
        const Transient = 1 << 3;
        const Stationary = 1 << 4;
        const ParticipatesInCycle = 1 << 5;
        const IgnoresCycle = 1 << 6;
        const FullScreenPrimary = 1 << 7;
        const FullScreenAuxiliary = 1 << 8;
        const FullScreenNone = 1 << 9;
        const FullScreenAllowsTiling = 1 << 11;
        const FullScreenDisallowsTiling = 1 << 12;
        const Primary = 1 << 16;
        const Auxiliary = 1 << 17;
        const CanJoinAllApplications = 1 << 18;
    }
}

define_bitflags! {
    /// Occlusion visibility state reported by `NSWindow::occlusionState` (`NSWindowOcclusionState`).
    pub struct NSWindowOcclusionState(NSUInteger) {
        const Visible = 1 << 1;
    }
}

define_bitflags! {
    /// Chrome and behavior flags for `NSWindow` and `NSPanel` (`NSWindowStyleMask`).
    pub struct NSWindowStyleMask(NSUInteger) {
        const Borderless = 0;
        const Titled = 1 << 0;
        const Closable = 1 << 1;
        const Miniaturizable = 1 << 2;
        const Resizable = 1 << 3;
        const UtilityWindow = 1 << 4;
        const DocModalWindow = 1 << 6;
        const NonactivatingPanel = 1 << 7;
        const TexturedBackground = 1 << 8;
        const UnifiedTitleAndToolbar = 1 << 12;
        const HUDWindow = 1 << 13;
        const FullScreen = 1 << 14;
        const FullSizeContentView = 1 << 15;
    }
}
