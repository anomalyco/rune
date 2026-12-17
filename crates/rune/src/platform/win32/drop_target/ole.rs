//! OLE apartment balance guard, COM panic boundary, modifier/effect translation, `CF_HDROP`
//! extraction, and `CFSTR_DROPDESCRIPTION` `HGLOBAL` marshaling for `platform/win32/drop_target.rs`.

/// Per-registration COM STA (`OleInitialize` / `OleUninitialize`) balance state (per-thread, never global).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OleApartment { initialized: bool }

impl OleApartment {
    pub(crate) const fn initialized() -> Self { Self { initialized: true } }
    pub(crate) fn take_uninitialize(&mut self) -> bool { std::mem::take(&mut self.initialized) }
}

/// Runs an `IDropTarget` body inside `catch_unwind`, mapping panics to `(Some(EFFECT_NONE), Ok(()))`.
pub(crate) fn run_com_drop_guarded<E>(f: impl FnOnce() -> Result<(), E>) -> (Option<u32>, Result<(), E>) {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(res) => (None, res),
        Err(_) => { eprintln!("rune: OLE drop target callback panicked"); (Some(super::session::EFFECT_NONE), Ok(())) }
    }
}

#[cfg(target_os = "windows")]
mod win {
    use std::path::PathBuf;
    use std::ptr;
    use std::sync::OnceLock;

    use rune_core::com::ole::IDataObject;
    use rune_core::com::{ComPtr, ComResult, HResult};
    use rune_win32::Win32::Foundation::GlobalFree;
    use rune_win32::Win32::System::Com::{
        DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
    };
    use rune_win32::Win32::System::DataExchange::RegisterClipboardFormatW;
    use rune_win32::Win32::System::Memory::{
        GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    use rune_win32::Win32::System::Ole::{
        CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
    };
    use rune_win32::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS};
    use rune_win32::Win32::UI::Shell::{
        CFSTR_DROPDESCRIPTION, DROPDESCRIPTION, DROPIMAGE_COPY, DROPIMAGE_INVALID, DROPIMAGE_LABEL,
        DROPIMAGE_LINK, DROPIMAGE_MOVE, DROPIMAGE_NONE, DROPIMAGE_WARNING, DROPIMAGETYPE,
        DragQueryFileW, HDROP,
    };

    use rune_transfer::drag_out::{DragOperation, DragOperations};
    use crate::el::{DropDescription, DropDescriptionKind, DropFeedback};
    use crate::platform::win32::win_com::OleMediumGuard;
    use crate::platform::win32::win_com::shell::{data_get_data, data_set_data};

    use super::run_com_drop_guarded;
    use super::super::session::{self, resolve_effect_bits};

    const _: () = {
        assert!(DROPEFFECT_NONE == session::EFFECT_NONE);
        assert!(DROPEFFECT_COPY == session::EFFECT_COPY);
        assert!(DROPEFFECT_MOVE == session::EFFECT_MOVE);
        assert!(DROPEFFECT_LINK == session::EFFECT_LINK);
    };

    /// Win32 OLE `MK_ALT` modifier flag (`oleidl.h`).
    pub(in crate::platform::win32::drop_target) const MK_ALT: u32 = 0x0020;

    /// Converts OLE `grfKeyState` (`MK_SHIFT`, `MK_CONTROL`, `MK_ALT`) into Rune's `Mods`.
    /// On Windows `cmd` mirrors `ctrl` per `Mods`'s cross-platform convention.
    pub(in crate::platform::win32::drop_target) fn mods_from_key_state(keys: MODIFIERKEYS_FLAGS) -> crate::Mods {
        let ctrl = keys & MK_CONTROL != 0;
        crate::Mods { shift: keys & MK_SHIFT != 0, cmd: ctrl, alt: keys & MK_ALT != 0, ctrl, logo: false }
    }

    pub(in crate::platform::win32::drop_target) fn operations_from_effect(effect: DROPEFFECT) -> DragOperations {
        let mut ops = DragOperations::NONE;
        if effect & DROPEFFECT_COPY != 0 { ops = ops.with(DragOperation::Copy); }
        if effect & DROPEFFECT_MOVE != 0 { ops = ops.with(DragOperation::Move); }
        if effect & DROPEFFECT_LINK != 0 { ops = ops.with(DragOperation::Link); }
        ops
    }

    pub(in crate::platform::win32::drop_target) fn operation_from_effect(effect: DROPEFFECT) -> Option<DragOperation> {
        if effect & DROPEFFECT_COPY != 0 { Some(DragOperation::Copy) }
        else if effect & DROPEFFECT_MOVE != 0 { Some(DragOperation::Move) }
        else if effect & DROPEFFECT_LINK != 0 { Some(DragOperation::Link) }
        else { None }
    }

    pub(in crate::platform::win32::drop_target) fn resolve_effect(
        has_files: bool, allowed: DROPEFFECT, feedback: Option<&DropFeedback>,
    ) -> DROPEFFECT {
        resolve_effect_bits(has_files, allowed, feedback)
    }

    pub(in crate::platform::win32::drop_target) fn read_allowed(out: *mut DROPEFFECT) -> DROPEFFECT {
        // SAFETY: OLE passes the allowed drop-effect bitmask in `*pdwEffect` on entry when non-null.
        if out.is_null() { DROPEFFECT_NONE } else { unsafe { *out } }
    }

    pub(in crate::platform::win32::drop_target) fn write_effect(out: *mut DROPEFFECT, effect: DROPEFFECT) {
        // SAFETY: OLE's out parameter for the effect the target offers.
        if !out.is_null() { unsafe { *out = effect; } }
    }

    pub(in crate::platform::win32::drop_target) fn guard_com(
        out: *mut DROPEFFECT, f: impl FnOnce() -> ComResult<()>,
    ) -> HResult {
        let (fallback, res) = run_com_drop_guarded(f);
        if let Some(bits) = fallback { write_effect(out, bits); }
        match res {
            Ok(()) => HResult::S_OK,
            Err(e) => e,
        }
    }

    fn drop_image_type(kind: DropDescriptionKind) -> DROPIMAGETYPE {
        match kind {
            DropDescriptionKind::None => DROPIMAGE_NONE,
            DropDescriptionKind::Copy => DROPIMAGE_COPY,
            DropDescriptionKind::Move => DROPIMAGE_MOVE,
            DropDescriptionKind::Link => DROPIMAGE_LINK,
            DropDescriptionKind::Label => DROPIMAGE_LABEL,
            DropDescriptionKind::Warning => DROPIMAGE_WARNING,
            _ => DROPIMAGE_NONE,
        }
    }

    /// Copies `text` into a NUL-terminated fixed UTF-16 buffer, stripping interior NULs and
    /// truncating without splitting surrogate pairs.
    pub(in crate::platform::win32::drop_target) fn write_wide_fixed<const N: usize>(text: &str, out: &mut [u16; N]) {
        out.fill(0);
        let cap = N.saturating_sub(1);
        if cap == 0 { return; }
        if text.is_ascii() {
            let mut len = 0usize;
            for &b in text.as_bytes() {
                if b == 0 { continue; }
                if len == cap { break; }
                out[len] = u16::from(b);
                len += 1;
            }
            return;
        }
        let mut len = 0usize;
        for ch in text.chars() {
            if ch == '\0' { continue; }
            let mut units = [0u16; 2];
            let encoded = ch.encode_utf16(&mut units);
            if len + encoded.len() > cap { break; }
            out[len..len + encoded.len()].copy_from_slice(encoded);
            len += encoded.len();
        }
    }

    pub(in crate::platform::win32::drop_target) fn drop_description_format() -> u16 {
        static FORMAT: OnceLock<u16> = OnceLock::new();
        // SAFETY: `CFSTR_DROPDESCRIPTION` is a static NUL-terminated UTF-16 string ("DropDescription").
        *FORMAT.get_or_init(|| unsafe { RegisterClipboardFormatW(CFSTR_DROPDESCRIPTION) as u16 })
    }

    pub(in crate::platform::win32::drop_target) fn build_drop_description(desc: Option<&DropDescription>) -> DROPDESCRIPTION {
        let mut raw = DROPDESCRIPTION::default();
        match desc {
            Some(d) => {
                let (mut message, mut insert) = ([0u16; 260], [0u16; 260]);
                write_wide_fixed(d.message(), &mut message);
                write_wide_fixed(d.insert_text(), &mut insert);
                raw.r#type = drop_image_type(d.kind());
                raw.szMessage = message;
                raw.szInsert = insert;
            }
            None => raw.r#type = DROPIMAGE_INVALID,
        }
        raw
    }

    fn hglobal_format(cf: u16) -> FORMATETC {
        FORMATETC { cfFormat: cf, ptd: ptr::null_mut(), dwAspect: DVASPECT_CONTENT, lindex: -1, tymed: TYMED_HGLOBAL as u32 }
    }

    /// Writes (or clears with `DROPIMAGE_INVALID`) `CFSTR_DROPDESCRIPTION` on `data`. Returns
    /// `true` if `data.SetData` accepted it; frees the HGLOBAL on failure.
    pub(in crate::platform::win32::drop_target) fn write_drop_description(
        data: &ComPtr<IDataObject>, desc: Option<&DropDescription>,
    ) -> bool {
        let fmt = drop_description_format();
        if fmt == 0 { return false; }
        let raw = build_drop_description(desc);
        // SAFETY: allocates a movable HGLOBAL holding `DROPDESCRIPTION`, populates it while locked,
        // and transfers ownership to `data.SetData` with `fRelease = true` (freeing on error).
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, std::mem::size_of::<DROPDESCRIPTION>());
            if h.is_null() { return false; }
            let locked = GlobalLock(h);
            if locked.is_null() { GlobalFree(h); return false; }
            ptr::write(locked.cast::<DROPDESCRIPTION>(), raw);
            GlobalUnlock(h);
            let stg = STGMEDIUM {
                tymed: TYMED_HGLOBAL as u32,
                u: STGMEDIUM_0 { hGlobal: h },
                pUnkForRelease: ptr::null_mut(),
            };
            if data_set_data(data, &hglobal_format(fmt), &stg, true).is_err() {
                GlobalFree(h);
                return false;
            }
            true
        }
    }

    /// Extracts shell file list (`CF_HDROP`) paths from `data`.
    pub(in crate::platform::win32::drop_target) fn hdrop_paths(data: &ComPtr<IDataObject>) -> Vec<PathBuf> {
        // SAFETY: a `CF_HDROP` medium holds an HDROP in its HGLOBAL, read and released here.
        unsafe {
            let Ok(medium) = data_get_data(data, &hglobal_format(CF_HDROP)) else { return Vec::new() };
            let medium = OleMediumGuard(medium);
            if medium.0.tymed != TYMED_HGLOBAL as u32 { return Vec::new(); }
            let drop_h = medium.0.u.hGlobal as HDROP;
            if drop_h.is_null() { return Vec::new(); }
            let count = DragQueryFileW(drop_h, u32::MAX, ptr::null_mut(), 0);
            let mut out = Vec::with_capacity((count as usize).min(1024));
            let mut buf = Vec::new();
            for i in 0..count {
                let len = DragQueryFileW(drop_h, i, ptr::null_mut(), 0) as usize;
                buf.resize(len + 1, 0);
                if DragQueryFileW(drop_h, i, buf.as_mut_ptr(), buf.len() as u32) as usize == len {
                    out.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
                }
            }
            out
        }
    }
}

#[cfg(target_os = "windows")]
pub(super) use win::*;
