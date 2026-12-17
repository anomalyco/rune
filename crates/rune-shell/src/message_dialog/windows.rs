//! Windows native message dialogs via `TaskDialogIndirect` (dynamically loaded from
//! `comctl32.dll`) with automatic fallback to `MessageBoxW` when ComCtl32 v6 is unavailable.
//!
//! Pure configuration, button-ID, UTF-16 encoding, and `MessageBoxW` fallback helpers live
//! outside `#[cfg(target_os = "windows")]` so they run in unit tests on every platform.

use super::{
    MessageButton, MessageDialog, MessageKind, MessageResult, combined_body,
    resolve_cancel_button_index, resolve_default_button_index,
};

/// Base Win32 button ID for custom `TASKDIALOG_BUTTON` entries, kept clear of standard Win32
/// dialog IDs (`IDOK = 1` .. `IDCONTINUE = 11`).
#[doc(hidden)] pub const BUTTON_ID_BASE: i32 = 1000;

/// Win32 `IDOK`.
#[doc(hidden)] pub const WIN32_IDOK: i32 = 1;
/// Win32 `IDCANCEL`.
#[doc(hidden)] pub const WIN32_IDCANCEL: i32 = 2;
/// Win32 `IDYES`.
#[doc(hidden)] pub const WIN32_IDYES: i32 = 6;
/// Win32 `IDNO`.
#[doc(hidden)] pub const WIN32_IDNO: i32 = 7;

// MessageBoxW style flag constants (from WinUser.h) kept platform-independent for unit testing.
#[doc(hidden)] pub const MB_OK: u32 = 0x0000_0000;
#[doc(hidden)] pub const MB_OKCANCEL: u32 = 0x0000_0001;
#[doc(hidden)] pub const MB_YESNOCANCEL: u32 = 0x0000_0003;
#[doc(hidden)] pub const MB_YESNO: u32 = 0x0000_0004;
#[doc(hidden)] pub const MB_ICONERROR: u32 = 0x0000_0010;
#[doc(hidden)] pub const MB_ICONWARNING: u32 = 0x0000_0030;
#[doc(hidden)] pub const MB_ICONINFORMATION: u32 = 0x0000_0040;
#[doc(hidden)] pub const MB_DEFBUTTON1: u32 = 0x0000_0000;
#[doc(hidden)] pub const MB_DEFBUTTON2: u32 = 0x0000_0100;
#[doc(hidden)] pub const MB_DEFBUTTON3: u32 = 0x0000_0200;

/// Encodes `text` as a NUL-terminated UTF-16 buffer, stripping any interior NUL characters.
#[doc(hidden)] pub fn encode_wide(text: &str) -> Vec<u16> {
    let mut wide = Vec::with_capacity(text.len() + 1);
    wide.extend(text.encode_utf16().filter(|&u| u != 0));
    wide.push(0);
    wide
}

/// Returns the custom `TASKDIALOG_BUTTON::nButtonID` for button `index`.
#[doc(hidden)] pub fn button_id_for_index(index: usize) -> Option<i32> {
    i32::try_from(index).ok()?.checked_add(BUTTON_ID_BASE)
}

/// Whether `TDF_ALLOW_DIALOG_CANCELLATION` should be enabled for this button set.
#[doc(hidden)] pub fn allow_cancellation(button_count: usize, cancel_idx: Option<usize>) -> bool {
    cancel_idx.is_some() || button_count <= 1
}

/// Maps the button ID returned by `TaskDialogIndirect` to a [`MessageResult`].
#[doc(hidden)] pub fn map_task_dialog_button(
    pressed_id: i32,
    button_count: usize,
    cancel_idx: Option<usize>,
) -> MessageResult {
    if pressed_id >= BUTTON_ID_BASE {
        let index = (pressed_id - BUTTON_ID_BASE) as usize;
        if index < button_count {
            return MessageResult::Clicked(index);
        }
    }
    if pressed_id == WIN32_IDCANCEL {
        return cancel_idx.map_or(MessageResult::Dismissed, MessageResult::Clicked);
    }
    MessageResult::Dismissed
}

/// Platform-neutral specification of a Win32 `TaskDialogIndirect` call.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct TaskDialogPlan {
    pub window_title: Option<String>,
    pub main_instruction: Option<String>,
    pub content: Option<String>,
    pub kind: MessageKind,
    pub buttons: Vec<(i32, String)>,
    pub default_button_id: i32,
    pub allow_cancellation: bool,
    pub cancel_idx: Option<usize>,
}

impl TaskDialogPlan {
    #[doc(hidden)] pub fn from_dialog(dialog: &MessageDialog) -> Self {
        let effective = dialog.effective_buttons();
        let default_idx = resolve_default_button_index(&effective);
        let cancel_idx = resolve_cancel_button_index(&effective);

        let buttons: Vec<(i32, String)> = effective
            .iter()
            .enumerate()
            .filter_map(|(i, btn)| Some((button_id_for_index(i)?, btn.label().to_owned())))
            .collect();

        let default_button_id = default_idx
            .and_then(button_id_for_index)
            .unwrap_or(BUTTON_ID_BASE);

        let window_title =
            (!dialog.title_text().is_empty()).then(|| dialog.title_text().to_owned());
        let main_instruction =
            (!dialog.message_text().is_empty()).then(|| dialog.message_text().to_owned());
        let content = dialog
            .detail_text()
            .filter(|d| !d.is_empty())
            .map(ToOwned::to_owned);

        Self {
            window_title,
            main_instruction,
            content,
            kind: dialog.message_kind(),
            allow_cancellation: allow_cancellation(buttons.len(), cancel_idx),
            buttons,
            default_button_id,
            cancel_idx,
        }
    }
}

/// Niche-packed `u32` button index (`val + 1`) so `Option<ButtonIx>` occupies 4 bytes
/// instead of 16 bytes on 64-bit targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
#[doc(hidden)] pub struct ButtonIx(std::num::NonZeroU32);

impl ButtonIx {
    const ZERO: Self = Self(std::num::NonZeroU32::MIN);

    #[inline]
    fn from_usize(v: usize) -> Option<Self> {
        u32::try_from(v)
            .ok()
            .and_then(|n| n.checked_add(1))
            .and_then(std::num::NonZeroU32::new)
            .map(Self)
    }

    #[inline]
    const fn get(self) -> usize {
        (self.0.get() - 1) as usize
    }
}

/// Fallback configuration and return-code mapping for Win32 `MessageBoxW`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct MessageBoxPlan {
    pub title: String,
    pub body: String,
    pub flags: u32,
    pub ok_idx: Option<ButtonIx>,
    pub yes_idx: Option<ButtonIx>,
    pub no_idx: Option<ButtonIx>,
    pub cancel_idx: Option<ButtonIx>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<MessageBoxPlan>() <= 72);

impl MessageBoxPlan {
    #[doc(hidden)] pub fn from_dialog(dialog: &MessageDialog) -> Self {
        let effective = dialog.effective_buttons();
        let default_idx = resolve_default_button_index(&effective).unwrap_or(0);
        let cancel_idx = resolve_cancel_button_index(&effective);

        let icon = match dialog.message_kind() {
            MessageKind::Info => MB_ICONINFORMATION,
            MessageKind::Warning => MB_ICONWARNING,
            MessageKind::Error => MB_ICONERROR,
        };

        let (btn_flags, def_flags, ok_idx, yes_idx, no_idx, mapped_cancel) =
            plan_message_box_buttons(&effective, default_idx, cancel_idx);

        Self {
            title: dialog.title_text().to_owned(),
            body: combined_body(dialog.message_text(), dialog.detail_text()),
            flags: btn_flags | icon | def_flags,
            ok_idx,
            yes_idx,
            no_idx,
            cancel_idx: mapped_cancel,
        }
    }

    #[doc(hidden)] pub fn map_response(&self, ret: i32) -> MessageResult {
        let map_ix = |ix: Option<ButtonIx>| {
            ix.map_or(MessageResult::Dismissed, |i| {
                MessageResult::Clicked(i.get())
            })
        };
        match ret {
            WIN32_IDOK => map_ix(self.ok_idx),
            WIN32_IDYES => map_ix(self.yes_idx),
            WIN32_IDNO => map_ix(self.no_idx),
            WIN32_IDCANCEL => map_ix(self.cancel_idx),
            _ => MessageResult::Dismissed,
        }
    }
}

fn plan_message_box_buttons(
    buttons: &[MessageButton],
    default_idx: usize,
    cancel_idx: Option<usize>,
) -> (
    u32,
    u32,
    Option<ButtonIx>,
    Option<ButtonIx>,
    Option<ButtonIx>,
    Option<ButtonIx>,
) {
    match buttons.len() {
        0 | 1 => (
            MB_OK,
            MB_DEFBUTTON1,
            Some(ButtonIx::ZERO),
            None,
            None,
            cancel_idx.and_then(ButtonIx::from_usize),
        ),
        2 => {
            if let Some(c_idx) = cancel_idx {
                let primary = usize::from(c_idx == 0);
                let def = if default_idx == c_idx {
                    MB_DEFBUTTON2
                } else {
                    MB_DEFBUTTON1
                };
                (
                    MB_OKCANCEL,
                    def,
                    ButtonIx::from_usize(primary),
                    None,
                    None,
                    ButtonIx::from_usize(c_idx),
                )
            } else {
                let def = if default_idx == 1 {
                    MB_DEFBUTTON2
                } else {
                    MB_DEFBUTTON1
                };
                (
                    MB_YESNO,
                    def,
                    None,
                    Some(ButtonIx::ZERO),
                    ButtonIx::from_usize(1),
                    None,
                )
            }
        }
        _ => {
            let c_idx = cancel_idx.unwrap_or(2);
            let (yes, no) = match c_idx {
                0 => (1, 2),
                1 => (0, 2),
                _ => (0, 1),
            };
            let def = if default_idx == no {
                MB_DEFBUTTON2
            } else if default_idx == c_idx {
                MB_DEFBUTTON3
            } else {
                MB_DEFBUTTON1
            };
            (
                MB_YESNOCANCEL,
                def,
                None,
                ButtonIx::from_usize(yes),
                ButtonIx::from_usize(no),
                ButtonIx::from_usize(c_idx),
            )
        }
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod native {
    use std::ptr::{null, null_mut};
    use std::sync::OnceLock;

    use rune_win32::Win32::Foundation::{FreeLibrary, HWND};
    use rune_win32::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use rune_win32::Win32::UI::Controls::{
        TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TD_ERROR_ICON,
        TD_INFORMATION_ICON, TD_WARNING_ICON, TDF_ALLOW_DIALOG_CANCELLATION,
        TDF_POSITION_RELATIVE_TO_WINDOW,
    };
    use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use rune_win32::Win32::UI::WindowsAndMessaging::MessageBoxW;
    use rune_win32::core::{BOOL, HRESULT, PCWSTR};

    use super::{MessageBoxPlan, TaskDialogPlan, encode_wide, map_task_dialog_button};
    use crate::message_dialog::{MessageDialog, MessageKind, MessageResult};

    type TaskDialogIndirectFn = unsafe extern "system" fn(
        ptaskconfig: *const TASKDIALOGCONFIG,
        pnbutton: *mut i32,
        pnradiobutton: *mut i32,
        pfverificationflagchecked: *mut BOOL,
    ) -> HRESULT;

    /// Owns the UTF-16 string buffers required to construct a valid `TASKDIALOGCONFIG` without
    /// any self-referential pointers.
    #[doc(hidden)] pub struct PreparedTaskDialog {
        plan: TaskDialogPlan,
        window_title: Option<Vec<u16>>,
        main_instruction: Option<Vec<u16>>,
        content: Option<Vec<u16>>,
        button_labels: Vec<(i32, Vec<u16>)>,
    }

    impl PreparedTaskDialog {
        #[doc(hidden)] pub fn from_dialog(dialog: &MessageDialog) -> Self {
            let plan = TaskDialogPlan::from_dialog(dialog);
            let window_title = plan.window_title.as_deref().map(encode_wide);
            let main_instruction = plan.main_instruction.as_deref().map(encode_wide);
            let content = plan.content.as_deref().map(encode_wide);
            let button_labels = plan
                .buttons
                .iter()
                .map(|(id, label)| (*id, encode_wide(label)))
                .collect();
            Self {
                plan,
                window_title,
                main_instruction,
                content,
                button_labels,
            }
        }

        /// Builds a stack-scoped `TASKDIALOGCONFIG` referencing this buffer's UTF-16 strings and
        /// passes it to `f`.
        #[doc(hidden)] pub fn with_config<R>(
            &self,
            hwnd_parent: HWND,
            f: impl FnOnce(&TASKDIALOGCONFIG) -> R,
        ) -> R {
            let td_buttons: Vec<TASKDIALOG_BUTTON> = self
                .button_labels
                .iter()
                .map(|(id, wide)| TASKDIALOG_BUTTON {
                    nButtonID: *id,
                    pszButtonText: wide.as_ptr(),
                })
                .collect();

            let mut flags = 0;
            if self.plan.allow_cancellation {
                flags |= TDF_ALLOW_DIALOG_CANCELLATION;
            }
            if !hwnd_parent.is_null() {
                flags |= TDF_POSITION_RELATIVE_TO_WINDOW;
            }

            let main_icon: PCWSTR = match self.plan.kind {
                MessageKind::Info => TD_INFORMATION_ICON,
                MessageKind::Warning => TD_WARNING_ICON,
                MessageKind::Error => TD_ERROR_ICON,
            };

            let config = TASKDIALOGCONFIG {
                cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
                hwndParent: hwnd_parent,
                dwFlags: flags,
                pszWindowTitle: self.window_title.as_deref().map_or(null(), <[u16]>::as_ptr),
                Anonymous1: TASKDIALOGCONFIG_0 {
                    pszMainIcon: main_icon,
                },
                pszMainInstruction: self
                    .main_instruction
                    .as_deref()
                    .map_or(null(), <[u16]>::as_ptr),
                pszContent: self.content.as_deref().map_or(null(), <[u16]>::as_ptr),
                cButtons: td_buttons.len() as u32,
                pButtons: td_buttons.as_ptr(),
                nDefaultButton: self.plan.default_button_id,
                ..Default::default()
            };

            f(&config)
        }

        #[doc(hidden)] pub fn map_pressed(&self, pressed_id: i32) -> MessageResult {
            map_task_dialog_button(pressed_id, self.plan.buttons.len(), self.plan.cancel_idx)
        }
    }

    fn resolve_task_dialog_indirect() -> Option<TaskDialogIndirectFn> {
        static FN_PTR: OnceLock<Option<TaskDialogIndirectFn>> = OnceLock::new();
        *FN_PTR.get_or_init(|| {
            let dll = encode_wide("comctl32.dll");
            // SAFETY: `dll` is a NUL-terminated UTF-16 system DLL name;
            // `LOAD_LIBRARY_SEARCH_SYSTEM32` honors active SxS ComCtl32 v6 activation contexts
            // while never searching the current working directory.
            let module =
                unsafe { LoadLibraryExW(dll.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
            if module.is_null() {
                return None;
            }
            // SAFETY: `module` is a valid HMODULE from `LoadLibraryExW`; the symbol name is
            // NUL-terminated ASCII.
            let symbol = unsafe { GetProcAddress(module, c"TaskDialogIndirect".as_ptr().cast()) };
            match symbol {
                Some(proc) => {
                    // SAFETY: `TaskDialogIndirect` in `comctl32.dll` has the exact `system`
                    // ABI signature declared by `TaskDialogIndirectFn`. The module stays loaded
                    // for the process lifetime while cached in `FN_PTR`.
                    Some(unsafe {
                        std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            TaskDialogIndirectFn,
                        >(proc)
                    })
                }
                None => {
                    // SAFETY: `module` was loaded above and no function pointer was retained.
                    unsafe { FreeLibrary(module) };
                    None
                }
            }
        })
    }

    #[doc(hidden)] pub fn show_native(dialog: &MessageDialog) -> MessageResult {
        // SAFETY: `GetActiveWindow` is safe to call on any thread; returns null when no window
        // exists on the calling thread (before App::run or after windows have closed).
        let hwnd_parent = unsafe { GetActiveWindow() };

        if let Some(task_dialog_indirect) = resolve_task_dialog_indirect() {
            let prepared = PreparedTaskDialog::from_dialog(dialog);
            let mut pressed_id: i32 = 0;
            let hr = prepared.with_config(hwnd_parent, |config| {
                // SAFETY: `config` and every UTF-16 buffer / button array it points to remain
                // alive for the entire synchronous `TaskDialogIndirect` call; `pressed_id` is a
                // valid out-pointer.
                unsafe { task_dialog_indirect(config, &mut pressed_id, null_mut(), null_mut()) }
            });
            if hr >= 0 {
                return prepared.map_pressed(pressed_id);
            }
        }

        show_message_box_fallback(dialog, hwnd_parent)
    }

    fn show_message_box_fallback(dialog: &MessageDialog, hwnd_parent: HWND) -> MessageResult {
        let plan = MessageBoxPlan::from_dialog(dialog);
        let title = encode_wide(&plan.title);
        let body = encode_wide(&plan.body);
        let title_ptr = if plan.title.is_empty() {
            null()
        } else {
            title.as_ptr()
        };
        // SAFETY: `body` and `title` are NUL-terminated UTF-16 strings alive for the call;
        // `hwnd_parent` is either null or the calling thread's active window.
        let ret = unsafe { MessageBoxW(hwnd_parent, body.as_ptr(), title_ptr, plan.flags) };
        if ret == 0 {
            return MessageResult::Unsupported;
        }
        plan.map_response(ret)
    }
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod live {
    use super::native;
    use crate::message_dialog::{MessageDialog, MessageResult};

    #[doc(hidden)] pub fn is_supported() -> bool {
        true
    }

    #[doc(hidden)] pub fn show(dialog: &MessageDialog) -> MessageResult {
        native::show_native(dialog)
    }
}
