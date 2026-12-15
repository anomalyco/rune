use alloc::{borrow::Cow, string::String};
use core::ffi::c_void;

use parking_lot::Mutex;
use windows::Win32::Foundation;

const EXCEPTION_CONTINUE_EXECUTION: i32 = -1;
const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

#[repr(C)]
#[allow(dead_code)]
struct ExceptionRecord {
    exception_code: Foundation::NTSTATUS,
    exception_flags: u32,
    exception_record: *mut ExceptionRecord,
    exception_address: *mut c_void,
    number_parameters: u32,
    exception_information: [usize; 15],
}

#[repr(C)]
#[allow(dead_code)]
struct ExceptionPointers {
    exception_record: *mut ExceptionRecord,
    context_record: *mut c_void,
}

type VectoredExceptionHandler =
    Option<unsafe extern "system" fn(exception_info: *mut ExceptionPointers) -> i32>;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn AddVectoredExceptionHandler(first: u32, handler: VectoredExceptionHandler) -> *mut c_void;
    fn RemoveVectoredExceptionHandler(handle: *const c_void) -> u32;
}

struct ExceptionHandlerState {
    count: usize,
    handle: *mut c_void,
}

// SAFETY: The opaque handle returned by `AddVectoredExceptionHandler` is only accessed
// while holding `EXCEPTION_HANDLER_STATE` and passed back to `RemoveVectoredExceptionHandler`.
unsafe impl Send for ExceptionHandlerState {}

// This is a mutex as opposed to an atomic as we need to completely
// lock everyone out until we have registered or unregistered the
// exception handler, otherwise really nasty races could happen.
//
// By routing all the registration through these functions we can guarantee
// there is either 1 or 0 exception handlers registered, not multiple.
static EXCEPTION_HANDLER_STATE: Mutex<ExceptionHandlerState> = Mutex::new(ExceptionHandlerState {
    count: 0,
    handle: core::ptr::null_mut(),
});

pub fn register_exception_handler() {
    let mut state = EXCEPTION_HANDLER_STATE.lock();
    if state.count == 0 {
        state.handle =
            unsafe { AddVectoredExceptionHandler(0, Some(output_debug_string_handler)) };
    }
    state.count += 1;
}

pub fn unregister_exception_handler() {
    let mut state = EXCEPTION_HANDLER_STATE.lock();
    if state.count == 0 {
        return;
    }
    state.count -= 1;
    if state.count == 0 && !state.handle.is_null() {
        unsafe { RemoveVectoredExceptionHandler(state.handle) };
        state.handle = core::ptr::null_mut();
    }
}

const MESSAGE_PREFIXES: &[(&str, log::Level)] = &[
    ("CORRUPTION", log::Level::Error),
    ("ERROR", log::Level::Error),
    ("WARNING", log::Level::Warn),
    // We intentionally suppress "INFO" messages down to debug
    // so that users are not innundated with info messages from the runtime.
    ("INFO", log::Level::Debug),
    ("MESSAGE", log::Level::Trace),
];

unsafe extern "system" fn output_debug_string_handler(
    exception_info: *mut ExceptionPointers,
) -> i32 {
    // See https://stackoverflow.com/a/41480827
    if exception_info.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let record_ptr = unsafe { (*exception_info).exception_record };
    if record_ptr.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let record = unsafe { &*record_ptr };
    let num_params = record.number_parameters as usize;
    if !(2..=record.exception_information.len()).contains(&num_params) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let params = &record.exception_information[..num_params];
    let len = params[0];
    let ptr = params[1];
    if len == 0 || ptr == 0 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let message = match record.exception_code {
        Foundation::DBG_PRINTEXCEPTION_C => {
            if len > isize::MAX as usize {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            // SAFETY: Win32 `DBG_PRINTEXCEPTION_C` passes `(byte_len, *const u8)` in
            // `ExceptionInformation[0..2]` for a valid debug string buffer.
            let bytes = unsafe { core::slice::from_raw_parts(ptr as *const u8, len) };
            let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
            String::from_utf8_lossy(bytes)
        }
        Foundation::DBG_PRINTEXCEPTION_WIDE_C => {
            if len > (isize::MAX as usize) / core::mem::size_of::<u16>()
                || ptr % core::mem::align_of::<u16>() != 0
            {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            // SAFETY: Win32 `DBG_PRINTEXCEPTION_WIDE_C` passes `(utf16_len, *const u16)` in
            // `ExceptionInformation[0..2]` for a valid wide debug string buffer.
            let words = unsafe { core::slice::from_raw_parts(ptr as *const u16, len) };
            let words = words.strip_suffix(&[0]).unwrap_or(words);
            Cow::Owned(String::from_utf16_lossy(words))
        }
        _ => return EXCEPTION_CONTINUE_SEARCH,
    };

    let message = match message.strip_prefix("D3D12 ") {
        Some(msg) => msg
            .trim_end_matches('\0')
            .trim_end_matches('\n')
            .trim_end_matches("[ STATE_CREATION WARNING #0: UNKNOWN]"),
        None => return EXCEPTION_CONTINUE_SEARCH,
    };

    let (message, level) = match MESSAGE_PREFIXES
        .iter()
        .find(|&&(prefix, _)| message.starts_with(prefix))
    {
        Some(&(prefix, level)) => (&message[prefix.len() + 2..], level),
        None => (message, log::Level::Debug),
    };

    if level == log::Level::Warn && message.contains("#82") {
        // This is are useless spammy warnings (#820, #821):
        // "The application did not pass any clear value to resource creation"
        return EXCEPTION_CONTINUE_SEARCH;
    }

    if level == log::Level::Warn && message.contains("DRAW_EMPTY_SCISSOR_RECTANGLE") {
        // This is normal, WebGPU allows passing empty scissor rectangles.
        return EXCEPTION_CONTINUE_SEARCH;
    }

    let _ = std::panic::catch_unwind(|| {
        log::log!(level, "{message}");
    });

    #[cfg(feature = "validation_canary")]
    if cfg!(debug_assertions) && level == log::Level::Error {
        use alloc::string::ToString as _;

        // Set canary and continue
        crate::VALIDATION_CANARY.add(message.to_string());
    }

    EXCEPTION_CONTINUE_EXECUTION
}
