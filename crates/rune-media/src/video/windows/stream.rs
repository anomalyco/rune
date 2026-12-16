//! In-memory media on Media Foundation: a read-only COM `IMFByteStream` over a
//! [`MediaStream`], so a container held in memory opens without a temporary file.

#![allow(unsafe_code)]

use super::mf;
use crate::video::MediaStream;
use crate::win_com::mf::{
    IMFAsyncCallback, IMFAsyncResult, IMFByteStream, IMFByteStreamVtbl,
    MFBYTESTREAM_IS_READABLE, MFBYTESTREAM_IS_SEEKABLE, MFBYTESTREAM_SEEK_ORIGIN,
};
use crate::win_com::{
    AgileComServer, ComInterface, ComPtr, ComResult, ComServer, ComUnknown, DxWrapper, Guid,
    HResult, IID_IAGILE_OBJECT, agile_iunknown_vtbl_for_slot, base_from_slot, drop_ftm, ffi_guard,
    io_error_to_hresult,
};
use core::ffi::c_void;
use core::sync::atomic::{AtomicPtr, AtomicU32};
use std::sync::{Mutex, MutexGuard};
use windows_sys::core::BOOL;

/// A read-only, single-vtable agile COM `IMFByteStream` over an in-memory [`MediaStream`].
#[repr(C)]
pub(super) struct ByteStreamCom {
    vtbl: *const IMFByteStreamVtbl,
    refs: AtomicU32,
    ftm: AtomicPtr<c_void>,
    stream: MediaStream,
    /// The cursor `Read` and `Seek` share. One lock covers reading at the cursor and moving it,
    /// so concurrent reads each start where the previous one ended.
    position: Mutex<u64>,
}

// Compile-time proof that `MediaStream` + `Mutex<u64>` are `Send + Sync`, justifying `IAgileObject`.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<MediaStream>();
    assert_send_sync::<Mutex<u64>>();
};

// SAFETY: `ByteStreamCom` is `#[repr(C)]` with `vtbl` at slot 0, heap-allocated via
// `Box::into_raw` with initial refcount 1, and answers `IUnknown`, `IMFByteStream`, and
// `IAgileObject` with the canonical slot-0 pointer.
unsafe impl ComServer for ByteStreamCom {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        if *iid == IMFByteStream::IID || *iid == IID_IAGILE_OBJECT {
            Some(this.cast::<c_void>())
        } else {
            None
        }
    }
}

// SAFETY: `ByteStreamCom` is `Send + Sync` (checked above), `refs` is atomic, and `ftm` is
// initialized to null and released in `Drop` via `drop_ftm`.
unsafe impl AgileComServer for ByteStreamCom {
    fn ftm_slot(&self) -> &AtomicPtr<c_void> {
        &self.ftm
    }
}

impl Drop for ByteStreamCom {
    fn drop(&mut self) {
        drop_ftm(&mut self.ftm, &self.refs);
    }
}

impl ByteStreamCom {
    const VTBL: IMFByteStreamVtbl = IMFByteStreamVtbl {
        base: agile_iunknown_vtbl_for_slot::<Self, 0>(),
        GetCapabilities: Self::get_capabilities,
        GetLength: Self::get_length,
        SetLength: Self::set_length,
        GetCurrentPosition: Self::get_current_position,
        SetCurrentPosition: Self::set_current_position,
        IsEndOfStream: Self::is_end_of_stream,
        Read: Self::read,
        BeginRead: Self::begin_read,
        EndRead: Self::end_read,
        Write: Self::write,
        BeginWrite: Self::begin_write,
        EndWrite: Self::end_write,
        Seek: Self::seek,
        Flush: Self::flush,
        Close: Self::close,
    };

    pub(super) fn create(stream: MediaStream) -> IMFByteStream {
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
            ftm: AtomicPtr::new(core::ptr::null_mut()),
            stream,
            position: Mutex::new(0),
        }))
        .cast::<c_void>();
        // SAFETY: `raw` is a non-null `ByteStreamCom` starting with `IMFByteStreamVtbl` and refcount 1.
        IMFByteStream(unsafe { ComPtr::from_raw(raw).unwrap_unchecked() })
    }

    fn cursor(&self) -> MutexGuard<'_, u64> {
        // A panic while holding the cursor leaves a whole position, so a poisoned lock is usable.
        self.position.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn position(&self) -> u64 {
        (*self.cursor()).min(self.stream.len())
    }

    /// Reads at the cursor into `dst` and advances it, returning the bytes read.
    fn read_at_cursor(&self, pb: *mut u8, cb: u32) -> ComResult<u32> {
        // A zero-byte read asks for nothing; `pb` may then be null (`from_raw_parts_mut` rejects
        // that even at length 0).
        if cb == 0 {
            return Ok(0);
        }
        if pb.is_null() {
            return Err(HResult::E_POINTER);
        }
        const STACK_CHUNK: usize = 16 * 1024;
        let len = self.stream.len();
        let mut position = self.cursor();
        let start = (*position).min(len);
        let remaining = len.saturating_sub(start);
        let want = (cb as usize)
            .min(remaining.min(usize::MAX as u64) as usize)
            .min(isize::MAX as usize);
        if want == 0 {
            return Ok(0);
        }
        // Stage reads into an initialized stack buffer and copy out via `copy_nonoverlapping` so
        // no `&mut [u8]` reference is ever formed over potentially uninitialized COM buffer `pb`.
        let mut buf = [0u8; STACK_CHUNK];
        let mut copied = 0usize;
        while copied < want {
            let step = (want - copied).min(STACK_CHUNK);
            let n = match self.stream.read_at(start + copied as u64, &mut buf[..step]) {
                Ok(n) => n,
                Err(_) if copied > 0 => break,
                Err(err) => return Err(io_error_to_hresult(err)),
            };
            if n == 0 {
                break;
            }
            let n = n.min(step);
            // SAFETY: `pb` is non-null and the `IMFByteStream` contract guarantees `cb` writable
            // bytes (`copied + n <= want <= cb as usize` and `<= isize::MAX`); `buf` is an
            // initialized local array disjoint from `pb`.
            unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), pb.add(copied), n) };
            copied += n;
            if n < step {
                break;
            }
        }
        *position = start.saturating_add(copied as u64).min(len);
        Ok(copied as u32)
    }

    unsafe extern "system" fn get_capabilities(this: *mut c_void, caps: *mut u32) -> HResult {
        if this.is_null() || caps.is_null() {
            return HResult::E_POINTER;
        }
        // SAFETY: `caps` was checked non-null and receives the single capabilities word.
        unsafe { caps.write(MFBYTESTREAM_IS_READABLE | MFBYTESTREAM_IS_SEEKABLE) };
        HResult::S_OK
    }

    unsafe extern "system" fn get_length(this: *mut c_void, length: *mut u64) -> HResult {
        if this.is_null() || length.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is slot 0 of a live `ByteStreamCom`.
            let me = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: `length` was checked non-null.
            unsafe { length.write(me.stream.len()) };
            Ok(())
        })
    }

    unsafe extern "system" fn set_length(_: *mut c_void, _: u64) -> HResult {
        HResult::E_NOTIMPL
    }

    unsafe extern "system" fn get_current_position(this: *mut c_void, pos: *mut u64) -> HResult {
        if this.is_null() || pos.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is slot 0 of a live `ByteStreamCom`.
            let me = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: `pos` was checked non-null.
            unsafe { pos.write(me.position()) };
            Ok(())
        })
    }

    unsafe extern "system" fn set_current_position(this: *mut c_void, pos: u64) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is slot 0 of a live `ByteStreamCom`.
            let me = unsafe { &*base_from_slot::<Self, 0>(this) };
            *me.cursor() = pos.min(me.stream.len());
            Ok(())
        })
    }

    unsafe extern "system" fn is_end_of_stream(this: *mut c_void, eos: *mut BOOL) -> HResult {
        if this.is_null() || eos.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is slot 0 of a live `ByteStreamCom`.
            let me = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: `eos` was checked non-null.
            unsafe { eos.write(i32::from(me.position() >= me.stream.len())) };
            Ok(())
        })
    }

    unsafe extern "system" fn read(
        this: *mut c_void,
        pb: *mut u8,
        cb: u32,
        pcbread: *mut u32,
    ) -> HResult {
        if this.is_null() || pcbread.is_null() || (cb > 0 && pb.is_null()) {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is slot 0 of a live `ByteStreamCom`.
            let me = unsafe { &*base_from_slot::<Self, 0>(this) };
            let read = me.read_at_cursor(pb, cb)?;
            // SAFETY: `pcbread` was checked non-null and is a valid out-parameter for this call.
            unsafe { pcbread.write(read) };
            Ok(())
        })
    }

    unsafe extern "system" fn begin_read(
        this: *mut c_void,
        pb: *mut u8,
        cb: u32,
        pcallback: *mut c_void,
        punkstate: *mut c_void,
    ) -> HResult {
        if this.is_null() || pcallback.is_null() || (cb > 0 && pb.is_null()) {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // Validate callback and Media Foundation availability before advancing the cursor.
            // SAFETY: `pcallback` and `punkstate` are caller-owned COM pointers live for this call.
            let callback = unsafe { IMFAsyncCallback::from_raw_borrowed(&pcallback) }
                .ok_or(HResult::E_POINTER)?;
            // SAFETY: see above; null is permitted and maps to `None`.
            let state = unsafe { ComUnknown::from_raw_borrowed(&punkstate) };
            let library = mf::library().map_err(|_| HResult::E_FAIL)?;
            // SAFETY: `this` is slot 0 of a live `ByteStreamCom`.
            let me = unsafe { &*base_from_slot::<Self, 0>(this) };
            let read = me.read_at_cursor(pb, cb)?;
            // Media Foundation's caller ends the read with `GetState()` on this result expecting
            // the state object it passed here, so that object travels as the result's state and
            // our byte count as its object.
            let result = library.async_read_result(callback, state, read).map_err(|_| HResult::E_FAIL)?;
            library.invoke(&result).map_err(|_| HResult::E_FAIL)
        })
    }

    unsafe extern "system" fn end_read(
        this: *mut c_void,
        presult: *mut c_void,
        pcbread: *mut u32,
    ) -> HResult {
        if this.is_null() || pcbread.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `presult` is a caller-owned `IMFAsyncResult` live for this call.
            let result =
                unsafe { IMFAsyncResult::from_raw_borrowed(&presult) }.ok_or(HResult::E_POINTER)?;
            // SAFETY: `pcbread` was checked non-null.
            unsafe { pcbread.write(mf::async_read_bytes(result)) };
            Ok(())
        })
    }

    unsafe extern "system" fn write(_: *mut c_void, _: *const u8, _: u32, _: *mut u32) -> HResult {
        HResult::E_ACCESSDENIED
    }

    unsafe extern "system" fn begin_write(
        _: *mut c_void,
        _: *const u8,
        _: u32,
        _: *mut c_void,
        _: *mut c_void,
    ) -> HResult {
        HResult::E_ACCESSDENIED
    }

    unsafe extern "system" fn end_write(
        _: *mut c_void,
        _: *mut c_void,
        _: *mut u32,
    ) -> HResult {
        HResult::E_ACCESSDENIED
    }

    unsafe extern "system" fn seek(
        this: *mut c_void,
        seekorigin: MFBYTESTREAM_SEEK_ORIGIN,
        llseekoffset: i64,
        _: u32,
        current_pos: *mut u64,
    ) -> HResult {
        if this.is_null() || current_pos.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is slot 0 of a live `ByteStreamCom`.
            let me = unsafe { &*base_from_slot::<Self, 0>(this) };
            let len = me.stream.len();
            let mut position = me.cursor();
            let base = match seekorigin.0 {
                0 => 0,         // msoBegin
                1 => *position, // msoCurrent
                _ => return Err(HResult::E_INVALIDARG),
            };
            let next = (base.min(i64::MAX as u64) as i64)
                .saturating_add(llseekoffset)
                .clamp(0, len.min(i64::MAX as u64) as i64);
            *position = next as u64;
            // SAFETY: `current_pos` was checked non-null.
            unsafe { current_pos.write(next as u64) };
            Ok(())
        })
    }

    unsafe extern "system" fn flush(_: *mut c_void) -> HResult {
        HResult::S_OK
    }

    unsafe extern "system" fn close(_: *mut c_void) -> HResult {
        HResult::S_OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win_com::IID_IMARSHAL;
    use core::mem::MaybeUninit;
    use std::sync::Arc;

    #[test]
    fn read_and_begin_read_validate_arguments_before_advancing_cursor() {
        let data: Arc<[u8]> = Arc::from((0u8..64).collect::<Vec<u8>>());
        let stream = ByteStreamCom::create(MediaStream::from_bytes(data, "video/mp4", "mp4"));
        let vtbl = stream.vtbl();
        let raw = stream.as_raw();
        let mut buf = [MaybeUninit::<u8>::uninit(); 16];
        let mut read = 0u32;

        // SAFETY: `raw` is a live `ByteStreamCom`; testing COM null-argument checks.
        unsafe {
            assert_eq!((vtbl.Read)(raw, buf.as_mut_ptr().cast(), 16, core::ptr::null_mut()), HResult::E_POINTER);
            assert_eq!((vtbl.Read)(raw, core::ptr::null_mut(), 16, &mut read), HResult::E_POINTER);
            assert_eq!(
                (vtbl.BeginRead)(raw, buf.as_mut_ptr().cast(), 16, core::ptr::null_mut(), core::ptr::null_mut()),
                HResult::E_POINTER
            );
            assert_eq!(
                (vtbl.BeginRead)(raw, core::ptr::null_mut(), 0, core::ptr::null_mut(), core::ptr::null_mut()),
                HResult::E_POINTER
            );

            let mut pos = u64::MAX;
            assert_eq!((vtbl.GetCurrentPosition)(raw, &mut pos), HResult::S_OK);
            assert_eq!(pos, 0, "failed argument validation must not advance cursor");

            // Zero-byte read with null `pb` and valid `pcbread` succeeds without moving cursor.
            read = 99;
            assert_eq!((vtbl.Read)(raw, core::ptr::null_mut(), 0, &mut read), HResult::S_OK);
            assert_eq!(read, 0);
        }
    }

    #[test]
    fn read_copies_across_multiple_chunks_into_uninit_buffer_and_aggregates_ftm() {
        let _com = crate::video::windows::still::ComGuard::init_mta().expect("MTA COM");
        let payload: Vec<u8> = (0..(40 * 1024 + 13)).map(|i| (i % 251) as u8).collect();
        let stream = ByteStreamCom::create(MediaStream::from_bytes(Arc::from(payload.as_slice()), "video/mp4", "mp4"));
        let vtbl = stream.vtbl();
        let raw = stream.as_raw();

        let mut dst = vec![MaybeUninit::<u8>::uninit(); payload.len() + 32];
        let mut read = 0u32;
        // SAFETY: `dst` has `payload.len() + 32` writable uninitialized bytes.
        unsafe {
            assert_eq!((vtbl.Read)(raw, dst.as_mut_ptr().cast(), dst.len() as u32, &mut read), HResult::S_OK);
        }
        assert_eq!(read as usize, payload.len());
        let got: Vec<u8> = dst[..payload.len()]
            .iter()
            .map(|b| {
                // SAFETY: `Read` initialized the first `read == payload.len()` bytes.
                unsafe { b.assume_init() }
            })
            .collect();
        assert_eq!(got, payload);

        // `QueryInterface(IID_IMARSHAL)` returns the lazily aggregated free-threaded marshaler.
        let mut marshal = core::ptr::null_mut();
        // SAFETY: `raw` is a live `ByteStreamCom`; `marshal` receives one owned reference on `S_OK`.
        unsafe {
            assert_eq!((vtbl.base.QueryInterface)(raw, &IID_IMARSHAL, &mut marshal), HResult::S_OK);
            assert!(!marshal.is_null());
            let unk = &*(*marshal.cast::<*const crate::win_com::IUnknownVtbl>());
            assert_eq!((unk.Release)(marshal), 1, "FTM QI must add exactly one ref");
        }

        // Verify `IMMNotificationClient` also aggregates FTM without double-AddRef or double-free.
        struct NoopHandler;
        impl crate::win_com::wasapi::NotificationHandler for NoopHandler {}
        let client = crate::win_com::wasapi::notification_client(NoopHandler);
        let mut client_marshal = core::ptr::null_mut();
        // SAFETY: `client` is a live `IMMNotificationClient` with initial refcount 1.
        unsafe {
            assert_eq!((client.vtbl().base.QueryInterface)(client.as_raw(), &IID_IMARSHAL, &mut client_marshal), HResult::S_OK);
            assert!(!client_marshal.is_null());
            let unk = &*(*client_marshal.cast::<*const crate::win_com::IUnknownVtbl>());
            assert_eq!((unk.Release)(client_marshal), 1, "FTM QI must add exactly one ref");
        }
    }
}
