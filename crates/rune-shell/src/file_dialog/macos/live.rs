//! Live AppKit `NSOpenPanel` / `NSSavePanel` presentation for macOS.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::future::Future;
use std::mem;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};

use rune_objc::app_kit::{
    NSApplication, NSButton, NSControlStateValueOff, NSControlStateValueOn, NSLayoutAttribute,
    NSMenu, NSMenuItem, NSModalResponse, NSModalResponseCancel, NSModalResponseOK, NSOpenPanel,
    NSPopUpButton, NSSavePanel, NSStackView, NSTextField, NSUserInterfaceLayoutOrientation,
    NSView, NSWindow,
};
use rune_objc::foundation::{NSArray, NSEdgeInsets, NSThread, NSURL};
use rune_objc::{
    AnyObject, Class, Imp, NSPoint, NSRect, NSSize, NSString, RcBlock, Retained, Sel,
    autoreleasepool, class, ivar_ptr_mut, msg_send, msg_send_super, register_once, sel,
};

use super::{
    OpenPanelConfig, PanelResponse, SaveFilterEntry, SavePanelConfig, outcome_from_panel_response,
    save_outcome_from_panel_response,
};
use crate::file_dialog::{
    DialogAnswer, DialogOutcome, FileDialogCheckbox, FileDialogChoiceResult, FileDialogError,
    FileDialogFilesResult, FileDialogKind, FileDialogOptions, FileDialogResult,
    SaveFileDialogResult, default_checked_ids,
};

static NEXT_PANEL_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// Active AppKit panels registered on the main thread so dropping a [`MacPanelFuture`]
    /// mid-dialog (for example when an overlay explicitly hides or closes) dismisses the panel
    /// via `NSSavePanel::cancel(None)` without storing a `!Send` AppKit handle inside the future.
    static ACTIVE_PANELS: RefCell<HashMap<u64, Retained<NSSavePanel>>> = RefCell::new(HashMap::new());
}

fn register_active_panel(id: u64, panel: Retained<NSSavePanel>) {
    ACTIVE_PANELS.with(|panels| {
        panels.borrow_mut().insert(id, panel);
    });
}

fn take_active_panel(id: u64) -> Option<Retained<NSSavePanel>> {
    ACTIVE_PANELS.with(|panels| panels.borrow_mut().remove(&id))
}

fn cancel_panel_on_main(id: u64) {
    if let Some(panel) = take_active_panel(id) {
        panel.cancel(None);
    }
}

#[derive(Default)]
struct DialogSlot {
    outcome: Option<DialogOutcome>,
    waker: Option<Waker>,
    cancelled: bool,
}

/// Future resolved when AppKit's `NSOpenPanel` or `NSSavePanel` completion handler runs.
///
/// Holds only the shared `Arc<Mutex<DialogSlot>>` and a monotonic panel token so it is
/// `Send + Unpin` even though the AppKit panel itself lives strictly on the main thread.
/// Dropping the future before completion cancels the active panel on the main thread.
struct MacPanelFuture {
    slot: Arc<Mutex<DialogSlot>>,
    cancel_id: Option<u64>,
}

impl Future for MacPanelFuture {
    type Output = DialogOutcome;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut slot = crate::sync::lock_unpoisoned(&this.slot);
        if let Some(outcome) = slot.outcome.take() {
            this.cancel_id = None;
            Poll::Ready(outcome)
        } else {
            slot.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

impl Drop for MacPanelFuture {
    fn drop(&mut self) {
        let Some(id) = self.cancel_id.take() else {
            return;
        };
        let still_pending = {
            let mut guard = crate::sync::lock_unpoisoned(&self.slot);
            guard.cancelled = true;
            guard.outcome.is_none()
        };
        if !still_pending {
            return;
        }
        if NSThread::is_main_thread() {
            cancel_panel_on_main(id);
        } else {
            crate::platform::main_queue::on_main(move || {
                if NSThread::is_main_thread() {
                    cancel_panel_on_main(id);
                }
            });
        }
    }
}

fn complete_slot(slot: &Arc<Mutex<DialogSlot>>, outcome: DialogOutcome) {
    let waker = {
        let mut guard = crate::sync::lock_unpoisoned(slot);
        if guard.outcome.is_some() {
            return;
        }
        guard.outcome = Some(outcome);
        guard.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

#[doc(hidden)] pub struct SaveFilterState {
    panel: Retained<NSSavePanel>,
    filters: Vec<SaveFilterEntry>,
}

const STATE_IVAR: &CStr = c"_state";

unsafe extern "C-unwind" fn save_filter_changed(
    this: *mut AnyObject,
    _cmd: Sel,
    sender: *mut NSPopUpButton,
) {
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: AppKit passes the live `NSPopUpButton` sender on the main thread.
        let Some(sender) = (unsafe { sender.as_ref() }) else {
            return;
        };
        // SAFETY: `_state` is declared on `RuneSavePanelFilterTarget` and holds null or a
        // `Box::into_raw(Box::new(SaveFilterState))` alive until `save_filter_dealloc`.
        let Some(state) = (unsafe {
            let slot = ivar_ptr_mut::<*mut c_void>(this, STATE_IVAR);
            slot.and_then(|s| ptr::read(s).cast::<SaveFilterState>().as_ref())
        }) else {
            return;
        };
        let idx = sender.index_of_selected_item();
        if let Some(entry) = usize::try_from(idx).ok().and_then(|i| state.filters.get(i)) {
            apply_save_filter(&state.panel, entry);
        }
    }));
    if caught.is_err() {
        eprintln!("rune: save panel filter callback panicked");
    }
}

unsafe extern "C-unwind" fn save_filter_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `this` is being deallocated; clear `_state`, drop the boxed state if initialized,
    // and forward to `-[NSObject dealloc]`.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, STATE_IVAR) {
            let raw = ptr::replace(slot, ptr::null_mut());
            if !raw.is_null() {
                drop(Box::from_raw(raw.cast::<SaveFilterState>()));
            }
        }
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

fn save_filter_target_class() -> &'static Class {
    static CLS: OnceLock<&'static Class> = OnceLock::new();
    register_once(&CLS, class!(NSObject), c"RuneSavePanelFilterTarget", |builder| {
        // SAFETY: `^v` matches the opaque `*mut c_void` pointer stored in `_state`.
        assert!(unsafe { builder.add_ivar::<*mut c_void>(STATE_IVAR, c"^v") });
        // SAFETY: `save_filter_changed` matches `void (*)(id, SEL, id)`.
        let changed_imp = unsafe {
            mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSPopUpButton),
                Imp,
            >(save_filter_changed)
        };
        // SAFETY: `save_filter_dealloc` matches `void (*)(id, SEL)`.
        let dealloc_imp = unsafe {
            mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                save_filter_dealloc,
            )
        };
        // SAFETY: Selector encodings match the registered function pointers.
        unsafe {
            let _ = builder.add_method(sel!(runeSaveFilterChanged:), changed_imp, c"v@:@");
            let _ = builder.add_method(sel!(dealloc), dealloc_imp, c"v@:");
        }
    })
}

#[doc(hidden)] pub struct SaveFilterTarget(Retained<AnyObject>);

impl SaveFilterTarget {
    fn new(state: SaveFilterState) -> Self {
        let cls = save_filter_target_class();
        // SAFETY: `RuneSavePanelFilterTarget` subclasses `NSObject`; `alloc`/`init` returns `+1`.
        let obj = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            let raw: *mut AnyObject = msg_send![alloc, init];
            Retained::from_retained(raw)
        }
        .expect("RuneSavePanelFilterTarget init returned nil");
        let boxed = Box::into_raw(Box::new(state)).cast::<c_void>();
        // SAFETY: `_state` is zero-initialized on `alloc` and released in `save_filter_dealloc`.
        unsafe {
            let slot = ivar_ptr_mut::<*mut c_void>(obj.as_ptr(), STATE_IVAR)
                .expect("missing _state ivar");
            ptr::write(slot, boxed);
        }
        Self(obj)
    }

    fn as_any_object(&self) -> &AnyObject {
        &self.0
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn invoke_filter_changed(&self, sender: &NSPopUpButton) {
        // SAFETY: `runeSaveFilterChanged:` is registered on `RuneSavePanelFilterTarget` above with
        // a single `NSPopUpButton *` argument and `()` return value on the main thread.
        unsafe {
            let _: () = msg_send![self.0.as_ptr(), runeSaveFilterChanged: sender.as_ptr()];
        }
    }
}

/// Owns the format pop-up menu's ObjC target for the lifetime of an `NSSavePanel`, clearing
/// `NSControl`'s weak target/action on drop so no dangling pointer can remain.
#[doc(hidden)] pub struct SaveFilterAccessory {
    #[doc(hidden)] pub popup: Retained<NSPopUpButton>,
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub label: Retained<NSTextField>,
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub target: SaveFilterTarget,
}

impl Drop for SaveFilterAccessory {
    fn drop(&mut self) {
        // SAFETY: `SaveFilterAccessory` is created and dropped on the main thread; clearing
        // target and action detaches the weak reference before `self.target` is released.
        unsafe {
            self.popup.set_target(None);
            self.popup.set_action(None);
        }
    }
}

/// Owns the optional format pop-up accessory and checkbox buttons for an `NSSavePanel`.
#[doc(hidden)] pub struct SavePanelAccessory {
    #[doc(hidden)] pub filter: Option<SaveFilterAccessory>,
    #[doc(hidden)] pub checkboxes: Vec<(String, Retained<NSButton>)>,
}

fn build_checkbox_buttons(
    checkboxes: &[FileDialogCheckbox],
) -> Vec<(String, Retained<NSButton>)> {
    checkboxes
        .iter()
        .map(|cb| {
            let title = NSString::from_str(&cb.label);
            // SAFETY: main-thread AppKit checkbox creation with no target/action.
            let button = unsafe { NSButton::checkbox_with_title(&title, None, None) };
            button.set_state(if cb.checked {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
            button.size_to_fit();
            (cb.id.clone(), button)
        })
        .collect()
}

fn attach_vertical_accessory(panel: &NSSavePanel, rows: &[&NSView]) {
    let ptrs: Vec<*const AnyObject> = rows.iter().map(|v| v.as_objc_ptr().cast_const()).collect();
    // SAFETY: `rows` borrows live `NSView` instances across `NSArray::from_ptrs`.
    let views = unsafe { NSArray::from_ptrs(&ptrs) };
    // SAFETY: caller verified main thread; `views` contains only valid `NSView` instances.
    let stack = unsafe { NSStackView::with_views(&views) };
    stack.set_orientation(NSUserInterfaceLayoutOrientation::Vertical);
    stack.set_alignment(NSLayoutAttribute::Leading);
    stack.set_spacing(6.0);
    stack.set_edge_insets(NSEdgeInsets {
        top: 8.0,
        left: 16.0,
        bottom: 8.0,
        right: 16.0,
    });
    let size = stack.fitting_size();
    stack.set_frame_size(size);
    panel.set_accessory_view(Some(&stack));
}

#[doc(hidden)] pub fn collect_checked_ids(checkboxes: &[(String, Retained<NSButton>)]) -> Vec<String> {
    checkboxes
        .iter()
        .filter_map(|(id, button)| (button.state() == NSControlStateValueOn).then(|| id.clone()))
        .collect()
}

fn apply_save_filter(panel: &NSSavePanel, entry: &SaveFilterEntry) {
    if let Some(exts) = &entry.allowed_file_types {
        panel.set_allows_other_file_types(false);
        let ns_exts: Vec<NSString> = exts.iter().map(|ext| NSString::from_str(ext)).collect();
        let ptrs: Vec<*const AnyObject> = ns_exts.iter().map(NSString::as_objc_ptr).collect();
        // SAFETY: `ns_exts` keeps every `NSString` alive across `NSArray::from_ptrs`.
        let array = unsafe { NSArray::from_ptrs(&ptrs) };
        // SAFETY: `array` contains only valid `NSString` elements.
        unsafe { panel.set_allowed_file_types(Some(&array)) };
    } else {
        // SAFETY: Passing `None` clears `allowedFileTypes`.
        unsafe { panel.set_allowed_file_types(None) };
        panel.set_allows_other_file_types(true);
    }
}

fn apply_common_panel_fields(
    panel: &NSSavePanel,
    title: Option<&str>,
    directory: Option<&Path>,
    prompt: Option<&str>,
    message: Option<&str>,
) {
    if let Some(title) = title {
        panel.set_title(Some(&NSString::from_str(title)));
    }
    if let Some(url) = directory
        .and_then(|d| d.to_str())
        .and_then(|dir_str| {
            NSURL::file_url_with_path_is_directory(&NSString::from_str(dir_str), true)
        })
    {
        panel.set_directory_url(Some(&url));
    }
    if let Some(prompt) = prompt {
        panel.set_prompt(Some(&NSString::from_str(prompt)));
    }
    if let Some(message) = message {
        panel.set_message(Some(&NSString::from_str(message)));
    }
}

fn apply_panel_file_name(panel: &NSSavePanel, file_name: Option<&str>) {
    if let Some(name) = file_name {
        panel.set_name_field_string_value(&NSString::from_str(name));
    }
}

/// Applies [`OpenPanelConfig`] to a freshly created AppKit [`NSOpenPanel`] and attaches checkbox
/// buttons in an `NSStackView` accessory view when `config.checkboxes` is non-empty.
#[doc(hidden)] pub fn configure_panel(
    panel: &NSOpenPanel,
    config: &OpenPanelConfig,
) -> Vec<(String, Retained<NSButton>)> {
    assert!(NSThread::is_main_thread(), "macOS file dialogs require the main thread");
    panel.set_can_choose_files(config.can_choose_files);
    panel.set_can_choose_directories(config.can_choose_directories);
    if config.can_create_directories {
        panel.set_can_create_directories(true);
    }
    panel.set_allows_multiple_selection(config.allows_multiple_selection);
    apply_common_panel_fields(
        panel,
        config.title.as_deref(),
        config.directory.as_deref(),
        config.prompt.as_deref(),
        config.message.as_deref(),
    );
    if let Some(exts) = &config.allowed_file_types {
        let ns_exts: Vec<NSString> = exts.iter().map(|ext| NSString::from_str(ext)).collect();
        let ptrs: Vec<*const AnyObject> = ns_exts.iter().map(NSString::as_objc_ptr).collect();
        // SAFETY: `ns_exts` keeps every `NSString` alive across `NSArray::from_ptrs`.
        let array = unsafe { NSArray::from_ptrs(&ptrs) };
        // SAFETY: `array` contains only valid `NSString` elements.
        unsafe { panel.set_allowed_file_types(Some(&array)) };
    }
    apply_panel_file_name(panel, config.file_name.as_deref());
    let checkboxes = build_checkbox_buttons(&config.checkboxes);
    if !checkboxes.is_empty() {
        let rows: Vec<&NSView> = checkboxes.iter().map(|(_, b)| -> &NSView { b }).collect();
        attach_vertical_accessory(panel, &rows);
        panel.set_accessory_view_disclosed(true);
    }
    checkboxes
}

fn build_save_filter_row(
    panel: &NSSavePanel,
    config: &SavePanelConfig,
) -> Option<(SaveFilterAccessory, Retained<NSStackView>)> {
    let first = config.filters.first()?;
    // SAFETY: caller verified main thread via `NSThread::is_main_thread()`.
    let label = unsafe { NSTextField::label_with_string(&NSString::from_str(&config.filter_label)) };
    label.size_to_fit();
    let zero_rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
    // SAFETY: caller verified main thread via `NSThread::is_main_thread()`.
    let popup = unsafe { NSPopUpButton::with_frame(zero_rect, false) };
    let empty = NSString::from_str("");
    // SAFETY: `popup` is a live `NSPopUpButton` on the main thread; `menu` returns `+0` or nil.
    let menu = unsafe {
        let raw: *mut NSMenu = msg_send![popup.as_objc_ptr(), menu];
        Retained::retain_raw(raw)
    };
    if let Some(menu) = menu {
        for entry in &config.filters {
            let title = NSString::from_str(&entry.label);
            // SAFETY: main-thread `NSMenuItem` allocation with `None` action selector.
            let item =
                unsafe { NSMenuItem::with_title_action_key_equivalent(&title, None, &empty) };
            menu.add_item(&item);
        }
    } else {
        for entry in &config.filters {
            popup.add_item_with_title(&NSString::from_str(&entry.label));
        }
    }
    // SAFETY: `config.filters` is non-empty (`first` returned `Some`), so index `0` is in bounds.
    unsafe { popup.select_item_at_index(0) };
    popup.size_to_fit();
    apply_save_filter(panel, first);
    // SAFETY: `panel` is a live `NSSavePanel`; retaining it gives `SaveFilterState` `+1` ownership.
    let retained_panel =
        unsafe { Retained::retain_raw(panel.as_ptr()) }.expect("NSSavePanel retain returned NULL");
    let target = SaveFilterTarget::new(SaveFilterState {
        panel: retained_panel,
        filters: config.filters.clone(),
    });
    // SAFETY: `popup` and `target` live on the main thread; `SaveFilterTarget` implements
    // `runeSaveFilterChanged:` and `SaveFilterAccessory::drop` clears target and action.
    unsafe {
        popup.set_target(Some(target.as_any_object()));
        popup.set_action(Some(sel!(runeSaveFilterChanged:)));
    }
    let ptrs = [label.as_objc_ptr().cast_const(), popup.as_objc_ptr().cast_const()];
    // SAFETY: `label` and `popup` are live `NSView` subclasses across `NSArray::from_ptrs`.
    let views = unsafe { NSArray::from_ptrs(&ptrs) };
    // SAFETY: caller verified main thread; `views` contains only valid `NSView` instances.
    let row = unsafe { NSStackView::with_views(&views) };
    row.set_orientation(NSUserInterfaceLayoutOrientation::Horizontal);
    row.set_alignment(NSLayoutAttribute::CenterY);
    row.set_spacing(8.0);
    Some((SaveFilterAccessory { popup, label, target }, row))
}

/// Applies [`SavePanelConfig`] to a freshly created AppKit [`NSSavePanel`] and attaches the
/// format pop-up menu and/or checkbox buttons in an `NSStackView` accessory view.
#[doc(hidden)] pub fn configure_save_panel(
    panel: &NSSavePanel,
    config: &SavePanelConfig,
) -> Option<SavePanelAccessory> {
    assert!(NSThread::is_main_thread(), "macOS file dialogs require the main thread");
    panel.set_can_create_directories(true);
    apply_common_panel_fields(
        panel,
        config.title.as_deref(),
        config.directory.as_deref(),
        config.prompt.as_deref(),
        config.message.as_deref(),
    );
    if let Some(name_field_label) = &config.name_field_label {
        let label = NSString::from_str(name_field_label);
        // SAFETY: `panel` and `label` are valid on the main thread.
        unsafe {
            let (): () = msg_send![panel.as_objc_ptr(), setNameFieldLabel: label.as_objc_ptr()];
        }
    }
    let filter_pair = build_save_filter_row(panel, config);
    // Apply allowed file types before setting the initial file name so AppKit does not
    // duplicate the extension when `isExtensionHidden` is false.
    apply_panel_file_name(panel, config.file_name.as_deref());
    let checkboxes = build_checkbox_buttons(&config.checkboxes);
    if filter_pair.is_none() && checkboxes.is_empty() {
        return None;
    }
    let filter = match (filter_pair, checkboxes.is_empty()) {
        (Some((acc, row)), true) => {
            row.set_edge_insets(NSEdgeInsets { top: 8.0, left: 16.0, bottom: 8.0, right: 16.0 });
            let size = row.fitting_size();
            row.set_frame_size(size);
            panel.set_accessory_view(Some(&row));
            Some(acc)
        }
        (Some((acc, row)), false) => {
            let mut rows: Vec<&NSView> = Vec::with_capacity(checkboxes.len() + 1);
            rows.push(&row);
            for (_, button) in &checkboxes {
                rows.push(button);
            }
            attach_vertical_accessory(panel, &rows);
            Some(acc)
        }
        (None, false) => {
            let rows: Vec<&NSView> = checkboxes.iter().map(|(_, b)| -> &NSView { b }).collect();
            attach_vertical_accessory(panel, &rows);
            None
        }
        (None, true) => unreachable!(),
    };
    Some(SavePanelAccessory { filter, checkboxes })
}

fn collect_paths(panel: &NSOpenPanel) -> Vec<PathBuf> {
    let urls = panel.urls();
    let count = urls.count();
    let mut paths = Vec::with_capacity(count);
    for i in 0..count {
        if let Some(obj) = urls.object_at_index(i) {
            // SAFETY: `NSOpenPanel.URLs` contains `NSURL` instances.
            let url = unsafe { obj.cast::<NSURL>() };
            if let Some(path) = url.path() {
                paths.push(PathBuf::from(path.to_string_utf8()));
            }
        }
    }
    paths
}

fn present_on_main(
    config: OpenPanelConfig,
    parent: Option<Retained<NSWindow>>,
    slot: Arc<Mutex<DialogSlot>>,
    cancel_id: u64,
) {
    if crate::sync::lock_unpoisoned(&slot).cancelled {
        return;
    }
    autoreleasepool(|| {
        // SAFETY: caller verified execution on the macOS main thread.
        let _app = unsafe { NSApplication::shared_application() };
        // SAFETY: caller verified execution on the macOS main thread.
        let panel = unsafe { NSOpenPanel::open_panel() };
        let checkboxes = configure_panel(&panel, &config);
        // SAFETY: `NSOpenPanel` is an Objective-C subclass of `NSSavePanel`.
        register_active_panel(cancel_id, unsafe { Retained::clone(&panel).cast::<NSSavePanel>() });

        let multiple = config.allows_multiple_selection;
        let panel_cell = RefCell::new(Some((Retained::clone(&panel), checkboxes)));
        let handler = RcBlock::new(move |response: NSModalResponse| {
            let _ = take_active_panel(cancel_id);
            let Some((panel, checkboxes)) = panel_cell.borrow_mut().take() else {
                return;
            };
            let modal = PanelResponse::from_raw(response, NSModalResponseOK, NSModalResponseCancel);
            let (paths, checked) = if modal == PanelResponse::Ok {
                (collect_paths(&panel), collect_checked_ids(&checkboxes))
            } else {
                (Vec::new(), Vec::new())
            };
            drop(checkboxes);
            drop(panel);
            complete_slot(&slot, outcome_from_panel_response(modal, multiple, paths, checked));
        });

        if let Some(window) = parent {
            // SAFETY: AppKit copies `handler` and invokes it on the main thread when dismissed.
            unsafe { panel.begin_sheet_modal_for_window(&window, &handler) };
        } else {
            // SAFETY: AppKit copies `handler` and invokes it on the main thread when dismissed.
            unsafe { panel.begin_with_completion_handler(&handler) };
        }
    });
}

fn present_save_on_main(
    config: SavePanelConfig,
    parent: Option<Retained<NSWindow>>,
    slot: Arc<Mutex<DialogSlot>>,
    cancel_id: u64,
) {
    if crate::sync::lock_unpoisoned(&slot).cancelled {
        return;
    }
    autoreleasepool(|| {
        // SAFETY: caller verified execution on the macOS main thread.
        let _app = unsafe { NSApplication::shared_application() };
        // SAFETY: caller verified execution on the macOS main thread.
        let panel = unsafe { NSSavePanel::save_panel() };
        let accessory = configure_save_panel(&panel, &config);
        register_active_panel(cancel_id, Retained::clone(&panel));
        let state_cell = RefCell::new(Some((Retained::clone(&panel), accessory, config.filters)));
        let handler = RcBlock::new(move |response: NSModalResponse| {
            let _ = take_active_panel(cancel_id);
            let Some((panel, accessory, filters)) = state_cell.borrow_mut().take() else {
                return;
            };
            let modal = PanelResponse::from_raw(response, NSModalResponseOK, NSModalResponseCancel);
            let path = if modal == PanelResponse::Ok {
                panel.url().and_then(|u| u.path()).map(|p| PathBuf::from(p.to_string_utf8()))
            } else {
                None
            };
            let selected = accessory
                .as_ref()
                .and_then(|acc| acc.filter.as_ref())
                .map_or(-1, |f| f.popup.index_of_selected_item());
            let checked = if modal == PanelResponse::Ok {
                accessory
                    .as_ref()
                    .map(|acc| collect_checked_ids(&acc.checkboxes))
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            drop(accessory);
            drop(panel);
            complete_slot(
                &slot,
                save_outcome_from_panel_response(modal, path, selected, &filters, checked),
            );
        });

        if let Some(window) = parent {
            // SAFETY: AppKit copies `handler` and invokes it on the main thread when dismissed.
            unsafe { panel.begin_sheet_modal_for_window(&window, &handler) };
        } else {
            // SAFETY: AppKit copies `handler` and invokes it on the main thread when dismissed.
            unsafe { panel.begin_with_completion_handler(&handler) };
        }
    });
}

fn start(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
    parent: Option<Retained<NSWindow>>,
) -> MacPanelFuture {
    let config = OpenPanelConfig::from_options(kind, multiple, &options);
    let slot = Arc::new(Mutex::new(DialogSlot::default()));
    let cancel_id = NEXT_PANEL_ID.fetch_add(1, Ordering::Relaxed);
    if NSThread::is_main_thread() {
        present_on_main(config, parent, Arc::clone(&slot), cancel_id);
    } else {
        drop(parent);
        let slot_clone = Arc::clone(&slot);
        crate::platform::main_queue::on_main(move || {
            if NSThread::is_main_thread() {
                present_on_main(config, None, slot_clone, cancel_id);
            } else {
                complete_slot(
                    &slot_clone,
                    Err(FileDialogError(
                        "macOS file dialogs require the main thread".into(),
                    )),
                );
            }
        });
    }
    MacPanelFuture {
        slot,
        cancel_id: Some(cancel_id),
    }
}

fn start_save(
    options: FileDialogOptions,
    parent: Option<Retained<NSWindow>>,
) -> MacPanelFuture {
    let config = SavePanelConfig::from_options(&options);
    let slot = Arc::new(Mutex::new(DialogSlot::default()));
    let cancel_id = NEXT_PANEL_ID.fetch_add(1, Ordering::Relaxed);
    if NSThread::is_main_thread() {
        present_save_on_main(config, parent, Arc::clone(&slot), cancel_id);
    } else {
        drop(parent);
        let slot_clone = Arc::clone(&slot);
        crate::platform::main_queue::on_main(move || {
            if NSThread::is_main_thread() {
                present_save_on_main(config, None, slot_clone, cancel_id);
            } else {
                complete_slot(
                    &slot_clone,
                    Err(FileDialogError(
                        "macOS file dialogs require the main thread".into(),
                    )),
                );
            }
        });
    }
    MacPanelFuture {
        slot,
        cancel_id: Some(cancel_id),
    }
}

#[doc(hidden)] pub async fn show(
    kind: FileDialogKind,
    options: FileDialogOptions,
) -> FileDialogResult {
    match kind {
        FileDialogKind::Save => start_save(options, None).await.map(DialogAnswer::into_single),
        FileDialogKind::Open | FileDialogKind::Folder => {
            start(kind, false, options, None).await.map(DialogAnswer::into_single)
        }
    }
}

#[doc(hidden)] pub async fn show_files(options: FileDialogOptions) -> FileDialogFilesResult {
    start(FileDialogKind::Open, true, options, None).await.map(DialogAnswer::into_many)
}

#[doc(hidden)] pub async fn show_folders(options: FileDialogOptions) -> FileDialogFilesResult {
    start(FileDialogKind::Folder, true, options, None).await.map(DialogAnswer::into_many)
}

#[doc(hidden)] pub async fn show_save(options: FileDialogOptions) -> SaveFileDialogResult {
    start_save(options, None).await.map(DialogAnswer::into_save_choice)
}

#[doc(hidden)] pub async fn show_choice(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
) -> FileDialogChoiceResult {
    let defaults = default_checked_ids(&options.checkboxes);
    let multiple = multiple && kind != FileDialogKind::Save;
    let outcome = match kind {
        FileDialogKind::Save => start_save(options, None).await,
        FileDialogKind::Open | FileDialogKind::Folder => start(kind, multiple, options, None).await,
    };
    outcome.map(|ans| ans.into_choice(multiple, &defaults))
}

#[doc(hidden)] pub fn show_outcome(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
    window: &winit::window::Window,
) -> Pin<Box<dyn Future<Output = DialogOutcome>>> {
    let parent = crate::platform::macos::ns_window(window);
    match kind {
        FileDialogKind::Save => Box::pin(start_save(options, parent)),
        FileDialogKind::Open | FileDialogKind::Folder => {
            Box::pin(start(kind, multiple, options, parent))
        }
    }
}

/// Presents a standalone macOS `NSOpenPanel` or `NSSavePanel` directly via
/// `beginWithCompletionHandler:` with `parent: None` so floating overlays never attach a sheet
/// to or reveal the app's main window.
#[doc(hidden)] pub fn show_standalone_outcome(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
) -> Pin<Box<dyn Future<Output = DialogOutcome>>> {
    match kind {
        FileDialogKind::Save => Box::pin(start_save(options, None)),
        FileDialogKind::Open | FileDialogKind::Folder => {
            Box::pin(start(kind, multiple, options, None))
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn active_panel_count_for_test() -> usize {
    ACTIVE_PANELS.with(|panels| panels.borrow().len())
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn drop_cancels_registered_panel_for_test(panel: Retained<NSSavePanel>) {
    let slot = Arc::new(Mutex::new(DialogSlot::default()));
    let cancel_id = NEXT_PANEL_ID.fetch_add(1, Ordering::Relaxed);
    register_active_panel(cancel_id, panel);
    assert!(ACTIVE_PANELS.with(|panels| panels.borrow().contains_key(&cancel_id)));
    let future = MacPanelFuture {
        slot: Arc::clone(&slot),
        cancel_id: Some(cancel_id),
    };
    drop(future);
    assert!(!ACTIVE_PANELS.with(|panels| panels.borrow().contains_key(&cancel_id)));
    assert!(crate::sync::lock_unpoisoned(&slot).cancelled);
}
