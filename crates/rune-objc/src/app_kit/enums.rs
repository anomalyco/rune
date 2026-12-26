//! Open `NS_ENUM` / `NS_CLOSED_ENUM` integer wrappers for `AppKit`.

use core::ffi::c_short;

use crate::runtime::{NSInteger, NSUInteger};

define_enum! {
    /// Orientation of an accessibility element (`NSAccessibilityOrientation`).
    pub struct NSAccessibilityOrientation(NSInteger) {
        const Unknown = 0;
        const Vertical = 1;
        const Horizontal = 2;
    }
}

define_enum! {
    /// Announcement priority for accessibility notifications (`NSAccessibilityPriorityLevel`).
    pub struct NSAccessibilityPriorityLevel(NSInteger) {
        const Low = 10;
        const Medium = 50;
        const High = 90;
    }
}

define_enum! {
    /// Visual severity style of an `NSAlert` (`NSAlertStyle`).
    pub struct NSAlertStyle(NSUInteger) {
        const Warning = 0;
        const Informational = 1;
        const Critical = 2;
    }
}

define_enum! {
    /// Activation policy for an application (`NSApplicationActivationPolicy`).
    pub struct NSApplicationActivationPolicy(NSInteger) {
        const Regular = 0;
        const Accessory = 1;
        const Prohibited = 2;
    }
}

define_enum! {
    /// Window backing-store buffering mode (`NSBackingStoreType`).
    pub struct NSBackingStoreType(NSUInteger) {
        const Retained = 0;
        const Nonretained = 1;
        const Buffered = 2;
    }
}

define_enum! {
    /// Placement of an image relative to a button's title (`NSCellImagePosition`).
    pub struct NSCellImagePosition(NSUInteger) {
        const NoImage = 0;
        const ImageOnly = 1;
        const ImageLeft = 2;
        const ImageRight = 3;
        const ImageBelow = 4;
        const ImageAbove = 5;
        const ImageOverlaps = 6;
        const ImageLeading = 7;
        const ImageTrailing = 8;
    }
}

define_enum! {
    /// Representation kind of an `NSColor` (`NSColorType`, macOS 10.13+).
    pub struct NSColorType(NSInteger) {
        const ComponentBased = 0;
        const Pattern = 1;
        const Catalog = 2;
    }
}

define_enum! {
    /// Edge or corner position for `NSCursor` frame-resize cursors (`NSCursorFrameResizePosition`).
    pub struct NSCursorFrameResizePosition(NSUInteger) {
        const Top = 1 << 0;
        const Left = 1 << 1;
        const Bottom = 1 << 2;
        const Right = 1 << 3;
        const TopLeft = (1 << 0) | (1 << 1);
        const TopRight = (1 << 0) | (1 << 3);
        const BottomLeft = (1 << 2) | (1 << 1);
        const BottomRight = (1 << 2) | (1 << 3);
    }
}

define_enum! {
    /// Color gamut supported by a display (`NSDisplayGamut`).
    pub struct NSDisplayGamut(NSInteger) {
        const SRGB = 1;
        const P3 = 2;
    }
}

define_enum! {
    /// Whether a dragging destination lies inside or outside the source app (`NSDraggingContext`).
    pub struct NSDraggingContext(NSInteger) {
        const OutsideApplication = 0;
        const WithinApplication = 1;
    }
}

define_enum! {
    /// Visual arrangement of multiple dragged items (`NSDraggingFormation`).
    pub struct NSDraggingFormation(NSInteger) {
        const Default = 0;
        const None = 1;
        const Pile = 2;
        const List = 3;
        const Stack = 4;
    }
}

define_enum! {
    /// Event subtype discriminator (`NSEventSubtype`).
    pub struct NSEventSubtype(c_short) {
        const WindowExposed = 0;
        const ApplicationActivated = 1;
        const ApplicationDeactivated = 2;
        const WindowMoved = 4;
        const ScreenChanged = 8;
        const PowerOff = 1;
        const MouseEvent = 0;
        const TabletPoint = 1;
        const TabletProximity = 2;
        const Touch = 3;
    }
}

define_enum! {
    /// Event kind discriminator (`NSEventType`).
    pub struct NSEventType(NSUInteger) {
        const LeftMouseDown = 1;
        const LeftMouseUp = 2;
        const RightMouseDown = 3;
        const RightMouseUp = 4;
        const MouseMoved = 5;
        const LeftMouseDragged = 6;
        const RightMouseDragged = 7;
        const MouseEntered = 8;
        const MouseExited = 9;
        const KeyDown = 10;
        const KeyUp = 11;
        const FlagsChanged = 12;
        const AppKitDefined = 13;
        const SystemDefined = 14;
        const ApplicationDefined = 15;
        const Periodic = 16;
        const CursorUpdate = 17;
        const Rotate = 18;
        const BeginGesture = 19;
        const EndGesture = 20;
        const ScrollWheel = 22;
        const TabletPoint = 23;
        const TabletProximity = 24;
        const OtherMouseDown = 25;
        const OtherMouseUp = 26;
        const OtherMouseDragged = 27;
        const Gesture = 29;
        const Magnify = 30;
        const Swipe = 31;
        const SmartMagnify = 32;
        const QuickLook = 33;
        const Pressure = 34;
        const DirectTouch = 37;
        const ChangeMode = 38;
        const MouseCancelled = 40;
    }
}

define_enum! {
    /// Tactile feedback pattern (`NSHapticFeedbackPattern`).
    pub struct NSHapticFeedbackPattern(NSInteger) {
        const Generic = 0;
        const Alignment = 1;
        const LevelChange = 2;
    }
}

define_enum! {
    /// Timing for performing haptic feedback (`NSHapticFeedbackPerformanceTime`).
    pub struct NSHapticFeedbackPerformanceTime(NSUInteger) {
        const Default = 0;
        const Now = 1;
        const DrawCompleted = 2;
    }
}

define_enum! {
    /// Resizing behavior for `NSImage` cap insets (`NSImageResizingMode`).
    ///
    /// Matches AppKit's `TARGET_ABI_USES_IOS_VALUES` split: on `aarch64` macOS,
    /// `Stretch = 0` and `Tile = 1`; on `x86_64` macOS, `Tile = 0` and `Stretch = 1`.
    pub struct NSImageResizingMode(NSInteger) {}
}

#[allow(non_upper_case_globals)]
impl NSImageResizingMode {
    /// Tiles the image to fill the destination (`0` on `x86_64`, `1` on `aarch64`).
    #[cfg(target_arch = "x86_64")]
    pub const Tile: Self = Self(0);
    /// Stretches the image to fill the destination (`1` on `x86_64`, `0` on `aarch64`).
    #[cfg(target_arch = "x86_64")]
    pub const Stretch: Self = Self(1);
    /// Stretches the image to fill the destination (`0` on `aarch64`, `1` on `x86_64`).
    #[cfg(not(target_arch = "x86_64"))]
    pub const Stretch: Self = Self(0);
    /// Tiles the image to fill the destination (`1` on `aarch64`, `0` on `x86_64`).
    #[cfg(not(target_arch = "x86_64"))]
    pub const Tile: Self = Self(1);
}

define_enum! {
    /// Image scaling mode for controls and image views (`NSImageScaling`).
    pub struct NSImageScaling(NSUInteger) {
        const ScaleProportionallyDown = 0;
        const ScaleAxesIndependently = 1;
        const ScaleNone = 2;
        const ScaleProportionallyUpOrDown = 3;
        const NSScaleProportionally = 0;
        const NSScaleToFit = 1;
        const NSScaleNone = 2;
    }
}

define_enum! {
    /// Auto Layout attribute (`NSLayoutAttribute`).
    pub struct NSLayoutAttribute(NSInteger) {
        const NotAnAttribute = 0;
        const Left = 1;
        const Right = 2;
        const Top = 3;
        const Bottom = 4;
        const Leading = 5;
        const Trailing = 6;
        const Width = 7;
        const Height = 8;
        const CenterX = 9;
        const CenterY = 10;
        const LastBaseline = 11;
        const Baseline = 11;
        const FirstBaseline = 12;
    }
}

define_enum! {
    /// Page orientation for `NSPrintInfo` (`NSPaperOrientation`).
    pub struct NSPaperOrientation(NSInteger) {
        const Portrait = 0;
        const Landscape = 1;
    }
}

define_enum! {
    /// Urgency level for `NSApplication::requestUserAttention:` (`NSRequestUserAttentionType`).
    pub struct NSRequestUserAttentionType(NSUInteger) {
        const CriticalRequest = 0;
        const InformationalRequest = 10;
    }
}

define_enum! {
    /// System scroll-bar appearance style (`NSScrollerStyle`).
    pub struct NSScrollerStyle(NSInteger) {
        const Legacy = 0;
        const Overlay = 1;
    }
}

define_enum! {
    /// Horizontal or vertical stack/layout orientation (`NSUserInterfaceLayoutOrientation`).
    pub struct NSUserInterfaceLayoutOrientation(NSInteger) {
        const Horizontal = 0;
        const Vertical = 1;
    }
}

define_enum! {
    /// Translucent backdrop material (`NSVisualEffectMaterial`).
    pub struct NSVisualEffectMaterial(NSInteger) {
        const AppearanceBased = 0;
        const Light = 1;
        const Dark = 2;
        const Titlebar = 3;
        const Selection = 4;
        const Menu = 5;
        const Popover = 6;
        const Sidebar = 7;
        const MediumLight = 8;
        const UltraDark = 9;
        const HeaderView = 10;
        const Sheet = 11;
        const WindowBackground = 12;
        const HUDWindow = 13;
        const FullScreenUI = 15;
        const ToolTip = 17;
        const ContentBackground = 18;
        const UnderWindowBackground = 21;
        const UnderPageBackground = 22;
    }
}

define_enum! {
    /// Order-in/order-out transition style for `NSWindow` (`NSWindowAnimationBehavior`).
    pub struct NSWindowAnimationBehavior(NSInteger) {
        const Default = 0;
        const None = 2;
        const DocumentWindow = 3;
        const UtilityWindow = 4;
        const AlertPanel = 5;
    }
}

define_enum! {
    /// Standard title-bar window button (`NSWindowButton`).
    pub struct NSWindowButton(NSUInteger) {
        const CloseButton = 0;
        const MiniaturizeButton = 1;
        const ZoomButton = 2;
        const ToolbarButton = 3;
        const DocumentIconButton = 4;
        const DocumentVersionsButton = 6;
    }
}

define_enum! {
    /// Relative z-ordering operation for `NSWindow::orderWindow:relativeTo:` (`NSWindowOrderingMode`).
    pub struct NSWindowOrderingMode(NSInteger) {
        const Above = 1;
        const Below = -1;
        const Out = 0;
    }
}

define_enum! {
    /// Screen-capture sharing policy for `NSWindow` (`NSWindowSharingType`).
    pub struct NSWindowSharingType(NSUInteger) {
        const None = 0;
        const ReadOnly = 1;
    }
}

define_enum! {
    /// Automatic window-tabbing preference (`NSWindowTabbingMode`).
    pub struct NSWindowTabbingMode(NSInteger) {
        const Automatic = 0;
        const Preferred = 1;
        const Disallowed = 2;
    }
}

define_enum! {
    /// Visibility of a window's title text (`NSWindowTitleVisibility`).
    pub struct NSWindowTitleVisibility(NSInteger) {
        const Visible = 0;
        const Hidden = 1;
    }
}
