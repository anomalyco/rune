//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("uiautomationcore.dll" "system" {
    pub fn UiaClientsAreListening() -> crate::core::BOOL;
    pub fn UiaDisconnectProvider(pprovider: *mut ::core::ffi::c_void) -> crate::core::HRESULT;
    pub fn UiaGetReservedMixedAttributeValue(punkmixedattributevalue: *mut *mut ::core::ffi::c_void) -> crate::core::HRESULT;
    pub fn UiaGetReservedNotSupportedValue(punknotsupportedvalue: *mut *mut ::core::ffi::c_void) -> crate::core::HRESULT;
    pub fn UiaHostProviderFromHwnd(hwnd: crate::Win32::Foundation::HWND, ppprovider: *mut *mut ::core::ffi::c_void) -> crate::core::HRESULT;
    pub fn UiaLookupId(r#type: AutomationIdentifierType, pguid: *const crate::core::GUID) -> i32;
    pub fn UiaRaiseAutomationEvent(pprovider: *mut ::core::ffi::c_void, id: UIA_EVENT_ID) -> crate::core::HRESULT;
    pub fn UiaRaiseAutomationPropertyChangedEvent(pprovider: *mut ::core::ffi::c_void, id: UIA_PROPERTY_ID, oldvalue: crate::Win32::System::Variant::VARIANT, newvalue: crate::Win32::System::Variant::VARIANT) -> crate::core::HRESULT;
    pub fn UiaRaiseStructureChangedEvent(pprovider: *mut ::core::ffi::c_void, structurechangetype: StructureChangeType, pruntimeid: *mut i32, cruntimeidlen: i32) -> crate::core::HRESULT;
    pub fn UiaReturnRawElementProvider(hwnd: crate::Win32::Foundation::HWND, wparam: crate::Win32::Foundation::WPARAM, lparam: crate::Win32::Foundation::LPARAM, el: *mut ::core::ffi::c_void) -> crate::Win32::Foundation::LRESULT;
});

crate::link::link!("user32.dll" "system" {
    pub fn NotifyWinEvent(event: u32, hwnd: crate::Win32::Foundation::HWND, idobject: i32, idchild: i32);
    pub fn SetWinEventHook(eventmin: u32, eventmax: u32, hmodwineventproc: crate::Win32::Foundation::HMODULE, pfnwineventproc: WINEVENTPROC, idprocess: u32, idthread: u32, dwflags: u32) -> HWINEVENTHOOK;
    pub fn UnhookWinEvent(hwineventhook: HWINEVENTHOOK) -> crate::core::BOOL;
});

pub type AutomationIdentifierType = i32;
pub type CaretPosition = i32;
pub type ExpandCollapseState = i32;
pub type HIGHCONTRASTW_FLAGS = u32;
pub type HWINEVENTHOOK = *mut ::core::ffi::c_void;
pub type LiveSetting = i32;
pub type NavigateDirection = i32;
pub type NotificationKind = i32;
pub type NotificationProcessing = i32;
pub type OrientationType = i32;
pub type ProviderOptions = i32;
pub type RowOrColumnMajor = i32;
pub type ScrollAmount = i32;
pub type StructureChangeType = i32;
pub type SupportedTextSelection = i32;
pub type TextPatternRangeEndpoint = i32;
pub type TextUnit = i32;
pub type ToggleState = i32;
pub type TreeScope = i32;
pub type UIA_ANNOTATIONTYPE = i32;
pub type UIA_CONTROLTYPE_ID = i32;
pub type UIA_EVENT_ID = i32;
pub type UIA_HEADINGLEVEL_ID = i32;
pub type UIA_LANDMARKTYPE_ID = i32;
pub type UIA_PATTERN_ID = i32;
pub type UIA_PROPERTY_ID = i32;
pub type UIA_STYLE_ID = i32;
pub type UIA_TEXTATTRIBUTE_ID = i32;
pub type WindowInteractionState = i32;
pub type WindowVisualState = i32;
pub type WINEVENTPROC = Option<unsafe extern "system" fn(hwineventhook: HWINEVENTHOOK, event: u32, hwnd: crate::Win32::Foundation::HWND, idobject: i32, idchild: i32, ideventthread: u32, dwmseventtime: u32)>;

pub const AnnotationType_Highlighted: UIA_ANNOTATIONTYPE = 60008i32;
pub const AnnotationType_SpellingError: UIA_ANNOTATIONTYPE = 60001i32;
pub const Assertive: LiveSetting = 2i32;
pub const AutomationIdentifierType_Property: AutomationIdentifierType = 0i32;
pub const CaretPosition_BeginningOfLine: CaretPosition = 2i32;
pub const CaretPosition_EndOfLine: CaretPosition = 1i32;
pub const CaretPosition_Unknown: CaretPosition = 0i32;
pub const ControlType_Property_GUID: crate::core::GUID = crate::core::GUID::from_u128(0xca774fea_28ac_4bc2_94ca_acec6d6c10a3);
pub const ExpandCollapseState_Collapsed: ExpandCollapseState = 0i32;
pub const ExpandCollapseState_Expanded: ExpandCollapseState = 1i32;
pub const ExpandCollapseState_LeafNode: ExpandCollapseState = 3i32;
pub const HCF_HIGHCONTRASTON: HIGHCONTRASTW_FLAGS = 1u32;
pub const HeadingLevel1: UIA_HEADINGLEVEL_ID = 80051i32;
pub const NavigateDirection_FirstChild: NavigateDirection = 3i32;
pub const NavigateDirection_LastChild: NavigateDirection = 4i32;
pub const NavigateDirection_NextSibling: NavigateDirection = 1i32;
pub const NavigateDirection_Parent: NavigateDirection = 0i32;
pub const NavigateDirection_PreviousSibling: NavigateDirection = 2i32;
pub const NotificationKind_Other: NotificationKind = 4i32;
pub const NotificationProcessing_All: NotificationProcessing = 2i32;
pub const NotificationProcessing_ImportantMostRecent: NotificationProcessing = 1i32;
pub const Off: LiveSetting = 0i32;
pub const OrientationType_Horizontal: OrientationType = 1i32;
pub const OrientationType_None: OrientationType = 0i32;
pub const OrientationType_Vertical: OrientationType = 2i32;
pub const Polite: LiveSetting = 1i32;
pub const ProviderOptions_ServerSideProvider: ProviderOptions = 2i32;
pub const ProviderOptions_UseComThreading: ProviderOptions = 32i32;
pub const RowOrColumnMajor_RowMajor: RowOrColumnMajor = 0i32;
pub const ScrollAmount_LargeDecrement: ScrollAmount = 0i32;
pub const ScrollAmount_LargeIncrement: ScrollAmount = 3i32;
pub const ScrollAmount_NoAmount: ScrollAmount = 2i32;
pub const ScrollAmount_SmallDecrement: ScrollAmount = 1i32;
pub const ScrollAmount_SmallIncrement: ScrollAmount = 4i32;
pub const StructureChangeType_ChildAdded: StructureChangeType = 0i32;
pub const StructureChangeType_ChildRemoved: StructureChangeType = 1i32;
pub const StructureChangeType_ChildrenInvalidated: StructureChangeType = 2i32;
pub const StyleId_BulletedList: UIA_STYLE_ID = 70015i32;
pub const StyleId_Custom: UIA_STYLE_ID = 70000i32;
pub const StyleId_Emphasis: UIA_STYLE_ID = 70013i32;
pub const StyleId_Heading1: UIA_STYLE_ID = 70001i32;
pub const StyleId_Heading2: UIA_STYLE_ID = 70002i32;
pub const StyleId_Heading3: UIA_STYLE_ID = 70003i32;
pub const StyleId_Heading4: UIA_STYLE_ID = 70004i32;
pub const StyleId_Heading5: UIA_STYLE_ID = 70005i32;
pub const StyleId_Heading6: UIA_STYLE_ID = 70006i32;
pub const StyleId_Heading7: UIA_STYLE_ID = 70007i32;
pub const StyleId_Heading8: UIA_STYLE_ID = 70008i32;
pub const StyleId_Heading9: UIA_STYLE_ID = 70009i32;
pub const StyleId_Normal: UIA_STYLE_ID = 70012i32;
pub const StyleId_NumberedList: UIA_STYLE_ID = 70016i32;
pub const StyleId_Quote: UIA_STYLE_ID = 70014i32;
pub const StyleId_Subtitle: UIA_STYLE_ID = 70011i32;
pub const StyleId_Title: UIA_STYLE_ID = 70010i32;
pub const SupportedTextSelection_None: SupportedTextSelection = 0i32;
pub const SupportedTextSelection_Single: SupportedTextSelection = 1i32;
pub const TextPatternRangeEndpoint_End: TextPatternRangeEndpoint = 1i32;
pub const TextPatternRangeEndpoint_Start: TextPatternRangeEndpoint = 0i32;
pub const TextUnit_Character: TextUnit = 0i32;
pub const TextUnit_Document: TextUnit = 6i32;
pub const TextUnit_Format: TextUnit = 1i32;
pub const TextUnit_Line: TextUnit = 3i32;
pub const TextUnit_Page: TextUnit = 5i32;
pub const TextUnit_Paragraph: TextUnit = 4i32;
pub const TextUnit_Word: TextUnit = 2i32;
pub const ToggleState_Indeterminate: ToggleState = 2i32;
pub const ToggleState_Off: ToggleState = 0i32;
pub const ToggleState_On: ToggleState = 1i32;
pub const TreeScope_Descendants: TreeScope = 4i32;
pub const UIA_AcceleratorKeyPropertyId: UIA_PROPERTY_ID = 30006i32;
pub const UIA_AnnotationTypesAttributeId: UIA_TEXTATTRIBUTE_ID = 40031i32;
pub const UIA_AriaPropertiesPropertyId: UIA_PROPERTY_ID = 30102i32;
pub const UIA_AriaRolePropertyId: UIA_PROPERTY_ID = 30101i32;
pub const UIA_AutomationFocusChangedEventId: UIA_EVENT_ID = 20005i32;
pub const UIA_AutomationIdPropertyId: UIA_PROPERTY_ID = 30011i32;
pub const UIA_ButtonControlTypeId: UIA_CONTROLTYPE_ID = 50000i32;
pub const UIA_CaretPositionAttributeId: UIA_TEXTATTRIBUTE_ID = 40038i32;
pub const UIA_CheckBoxControlTypeId: UIA_CONTROLTYPE_ID = 50002i32;
pub const UIA_ClassNamePropertyId: UIA_PROPERTY_ID = 30012i32;
pub const UIA_ComboBoxControlTypeId: UIA_CONTROLTYPE_ID = 50003i32;
pub const UIA_ControllerForPropertyId: UIA_PROPERTY_ID = 30104i32;
pub const UIA_ControlTypePropertyId: UIA_PROPERTY_ID = 30003i32;
pub const UIA_CultureAttributeId: UIA_TEXTATTRIBUTE_ID = 40004i32;
pub const UIA_CulturePropertyId: UIA_PROPERTY_ID = 30015i32;
pub const UIA_CustomControlTypeId: UIA_CONTROLTYPE_ID = 50025i32;
pub const UIA_CustomLandmarkTypeId: UIA_LANDMARKTYPE_ID = 80000i32;
pub const UIA_DataGridControlTypeId: UIA_CONTROLTYPE_ID = 50028i32;
pub const UIA_DataItemControlTypeId: UIA_CONTROLTYPE_ID = 50029i32;
pub const UIA_DocumentControlTypeId: UIA_CONTROLTYPE_ID = 50030i32;
pub const UIA_E_ELEMENTNOTAVAILABLE: u32 = 2147746305u32;
pub const UIA_E_ELEMENTNOTENABLED: u32 = 2147746304u32;
pub const UIA_E_INVALIDOPERATION: u32 = 2148734217u32;
pub const UIA_E_NOTSUPPORTED: u32 = 2147746308u32;
pub const UIA_EditControlTypeId: UIA_CONTROLTYPE_ID = 50004i32;
pub const UIA_ExpandCollapseExpandCollapseStatePropertyId: UIA_PROPERTY_ID = 30070i32;
pub const UIA_ExpandCollapsePatternId: UIA_PATTERN_ID = 10005i32;
pub const UIA_FormLandmarkTypeId: UIA_LANDMARKTYPE_ID = 80001i32;
pub const UIA_FrameworkIdPropertyId: UIA_PROPERTY_ID = 30024i32;
pub const UIA_FullDescriptionPropertyId: UIA_PROPERTY_ID = 30159i32;
pub const UIA_GridColumnCountPropertyId: UIA_PROPERTY_ID = 30063i32;
pub const UIA_GridItemColumnPropertyId: UIA_PROPERTY_ID = 30065i32;
pub const UIA_GridItemColumnSpanPropertyId: UIA_PROPERTY_ID = 30067i32;
pub const UIA_GridItemPatternId: UIA_PATTERN_ID = 10007i32;
pub const UIA_GridItemRowPropertyId: UIA_PROPERTY_ID = 30064i32;
pub const UIA_GridItemRowSpanPropertyId: UIA_PROPERTY_ID = 30066i32;
pub const UIA_GridPatternId: UIA_PATTERN_ID = 10006i32;
pub const UIA_GridRowCountPropertyId: UIA_PROPERTY_ID = 30062i32;
pub const UIA_GroupControlTypeId: UIA_CONTROLTYPE_ID = 50026i32;
pub const UIA_HasKeyboardFocusPropertyId: UIA_PROPERTY_ID = 30008i32;
pub const UIA_HeaderItemControlTypeId: UIA_CONTROLTYPE_ID = 50035i32;
pub const UIA_HeadingLevelPropertyId: UIA_PROPERTY_ID = 30173i32;
pub const UIA_HelpTextPropertyId: UIA_PROPERTY_ID = 30013i32;
pub const UIA_HyperlinkControlTypeId: UIA_CONTROLTYPE_ID = 50005i32;
pub const UIA_ImageControlTypeId: UIA_CONTROLTYPE_ID = 50006i32;
pub const UIA_InvokePatternId: UIA_PATTERN_ID = 10000i32;
pub const UIA_IsContentElementPropertyId: UIA_PROPERTY_ID = 30017i32;
pub const UIA_IsControlElementPropertyId: UIA_PROPERTY_ID = 30016i32;
pub const UIA_IsDialogPropertyId: UIA_PROPERTY_ID = 30174i32;
pub const UIA_IsEnabledPropertyId: UIA_PROPERTY_ID = 30010i32;
pub const UIA_IsKeyboardFocusablePropertyId: UIA_PROPERTY_ID = 30009i32;
pub const UIA_IsOffscreenPropertyId: UIA_PROPERTY_ID = 30022i32;
pub const UIA_IsPasswordPropertyId: UIA_PROPERTY_ID = 30019i32;
pub const UIA_IsReadOnlyAttributeId: UIA_TEXTATTRIBUTE_ID = 40015i32;
pub const UIA_IsRequiredForFormPropertyId: UIA_PROPERTY_ID = 30025i32;
pub const UIA_LabeledByPropertyId: UIA_PROPERTY_ID = 30018i32;
pub const UIA_LandmarkTypePropertyId: UIA_PROPERTY_ID = 30157i32;
pub const UIA_LevelPropertyId: UIA_PROPERTY_ID = 30154i32;
pub const UIA_ListControlTypeId: UIA_CONTROLTYPE_ID = 50008i32;
pub const UIA_ListItemControlTypeId: UIA_CONTROLTYPE_ID = 50007i32;
pub const UIA_LiveRegionChangedEventId: UIA_EVENT_ID = 20024i32;
pub const UIA_LiveSettingPropertyId: UIA_PROPERTY_ID = 30135i32;
pub const UIA_LocalizedControlTypePropertyId: UIA_PROPERTY_ID = 30004i32;
pub const UIA_LocalizedLandmarkTypePropertyId: UIA_PROPERTY_ID = 30158i32;
pub const UIA_MainLandmarkTypeId: UIA_LANDMARKTYPE_ID = 80002i32;
pub const UIA_MenuBarControlTypeId: UIA_CONTROLTYPE_ID = 50010i32;
pub const UIA_MenuControlTypeId: UIA_CONTROLTYPE_ID = 50009i32;
pub const UIA_MenuItemControlTypeId: UIA_CONTROLTYPE_ID = 50011i32;
pub const UIA_NamePropertyId: UIA_PROPERTY_ID = 30005i32;
pub const UIA_NativeWindowHandlePropertyId: UIA_PROPERTY_ID = 30020i32;
pub const UIA_NavigationLandmarkTypeId: UIA_LANDMARKTYPE_ID = 80003i32;
pub const UIA_OrientationPropertyId: UIA_PROPERTY_ID = 30023i32;
pub const UIA_PaneControlTypeId: UIA_CONTROLTYPE_ID = 50033i32;
pub const UIA_PositionInSetPropertyId: UIA_PROPERTY_ID = 30152i32;
pub const UIA_ProgressBarControlTypeId: UIA_CONTROLTYPE_ID = 50012i32;
pub const UIA_ProviderDescriptionPropertyId: UIA_PROPERTY_ID = 30107i32;
pub const UIA_RadioButtonControlTypeId: UIA_CONTROLTYPE_ID = 50013i32;
pub const UIA_RangeValueIsReadOnlyPropertyId: UIA_PROPERTY_ID = 30048i32;
pub const UIA_RangeValueLargeChangePropertyId: UIA_PROPERTY_ID = 30051i32;
pub const UIA_RangeValueMaximumPropertyId: UIA_PROPERTY_ID = 30050i32;
pub const UIA_RangeValueMinimumPropertyId: UIA_PROPERTY_ID = 30049i32;
pub const UIA_RangeValuePatternId: UIA_PATTERN_ID = 10003i32;
pub const UIA_RangeValueSmallChangePropertyId: UIA_PROPERTY_ID = 30052i32;
pub const UIA_RangeValueValuePropertyId: UIA_PROPERTY_ID = 30047i32;
pub const UIA_ScrollBarControlTypeId: UIA_CONTROLTYPE_ID = 50014i32;
pub const UIA_ScrollHorizontallyScrollablePropertyId: UIA_PROPERTY_ID = 30057i32;
pub const UIA_ScrollHorizontalScrollPercentPropertyId: UIA_PROPERTY_ID = 30053i32;
pub const UIA_ScrollHorizontalViewSizePropertyId: UIA_PROPERTY_ID = 30054i32;
pub const UIA_ScrollItemPatternId: UIA_PATTERN_ID = 10017i32;
pub const UIA_ScrollPatternId: UIA_PATTERN_ID = 10004i32;
pub const UIA_ScrollPatternNoScroll: f64 = -1f64;
pub const UIA_ScrollVerticallyScrollablePropertyId: UIA_PROPERTY_ID = 30058i32;
pub const UIA_ScrollVerticalScrollPercentPropertyId: UIA_PROPERTY_ID = 30055i32;
pub const UIA_ScrollVerticalViewSizePropertyId: UIA_PROPERTY_ID = 30056i32;
pub const UIA_SearchLandmarkTypeId: UIA_LANDMARKTYPE_ID = 80004i32;
pub const UIA_Selection_InvalidatedEventId: UIA_EVENT_ID = 20013i32;
pub const UIA_SelectionCanSelectMultiplePropertyId: UIA_PROPERTY_ID = 30060i32;
pub const UIA_SelectionIsSelectionRequiredPropertyId: UIA_PROPERTY_ID = 30061i32;
pub const UIA_SelectionItem_ElementAddedToSelectionEventId: UIA_EVENT_ID = 20010i32;
pub const UIA_SelectionItem_ElementRemovedFromSelectionEventId: UIA_EVENT_ID = 20011i32;
pub const UIA_SelectionItem_ElementSelectedEventId: UIA_EVENT_ID = 20012i32;
pub const UIA_SelectionItemIsSelectedPropertyId: UIA_PROPERTY_ID = 30079i32;
pub const UIA_SelectionItemPatternId: UIA_PATTERN_ID = 10010i32;
pub const UIA_SelectionPatternId: UIA_PATTERN_ID = 10001i32;
pub const UIA_SeparatorControlTypeId: UIA_CONTROLTYPE_ID = 50038i32;
pub const UIA_SizeOfSetPropertyId: UIA_PROPERTY_ID = 30153i32;
pub const UIA_SliderControlTypeId: UIA_CONTROLTYPE_ID = 50015i32;
pub const UIA_SpinnerControlTypeId: UIA_CONTROLTYPE_ID = 50016i32;
pub const UIA_StatusBarControlTypeId: UIA_CONTROLTYPE_ID = 50017i32;
pub const UIA_StyleIdAttributeId: UIA_TEXTATTRIBUTE_ID = 40034i32;
pub const UIA_TabControlTypeId: UIA_CONTROLTYPE_ID = 50018i32;
pub const UIA_TabItemControlTypeId: UIA_CONTROLTYPE_ID = 50019i32;
pub const UIA_TableControlTypeId: UIA_CONTROLTYPE_ID = 50036i32;
pub const UIA_TableItemPatternId: UIA_PATTERN_ID = 10013i32;
pub const UIA_TablePatternId: UIA_PATTERN_ID = 10012i32;
pub const UIA_TableRowOrColumnMajorPropertyId: UIA_PROPERTY_ID = 30083i32;
pub const UIA_Text_TextChangedEventId: UIA_EVENT_ID = 20015i32;
pub const UIA_Text_TextSelectionChangedEventId: UIA_EVENT_ID = 20014i32;
pub const UIA_TextChildPatternId: UIA_PATTERN_ID = 10029i32;
pub const UIA_TextControlTypeId: UIA_CONTROLTYPE_ID = 50020i32;
pub const UIA_TextPattern2Id: UIA_PATTERN_ID = 10024i32;
pub const UIA_TextPatternId: UIA_PATTERN_ID = 10014i32;
pub const UIA_ThumbControlTypeId: UIA_CONTROLTYPE_ID = 50027i32;
pub const UIA_TogglePatternId: UIA_PATTERN_ID = 10015i32;
pub const UIA_ToggleToggleStatePropertyId: UIA_PROPERTY_ID = 30086i32;
pub const UIA_ToolBarControlTypeId: UIA_CONTROLTYPE_ID = 50021i32;
pub const UIA_ToolTipControlTypeId: UIA_CONTROLTYPE_ID = 50022i32;
pub const UIA_TreeControlTypeId: UIA_CONTROLTYPE_ID = 50023i32;
pub const UIA_TreeItemControlTypeId: UIA_CONTROLTYPE_ID = 50024i32;
pub const UIA_ValueIsReadOnlyPropertyId: UIA_PROPERTY_ID = 30046i32;
pub const UIA_ValuePatternId: UIA_PATTERN_ID = 10002i32;
pub const UIA_ValueValuePropertyId: UIA_PROPERTY_ID = 30045i32;
pub const UIA_Window_WindowClosedEventId: UIA_EVENT_ID = 20017i32;
pub const UIA_Window_WindowOpenedEventId: UIA_EVENT_ID = 20016i32;
pub const UIA_WindowControlTypeId: UIA_CONTROLTYPE_ID = 50032i32;
pub const UIA_WindowIsModalPropertyId: UIA_PROPERTY_ID = 30077i32;
pub const UIA_WindowPatternId: UIA_PATTERN_ID = 10009i32;
pub const UiaAppendRuntimeId: u32 = 3u32;
pub const UiaRootObjectId: i32 = -25i32;
pub const WindowInteractionState_ReadyForUserInteraction: WindowInteractionState = 2i32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct HIGHCONTRASTW {
    pub cbSize: u32,
    pub dwFlags: HIGHCONTRASTW_FLAGS,
    pub lpszDefaultScheme: crate::core::PWSTR,
}

impl Default for HIGHCONTRASTW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct UiaPoint {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct UiaRect {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}
