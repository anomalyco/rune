//! In-memory media on Media Foundation: a read-only COM `IMFByteStream` over a
//! [`MediaStream`], so a container held in memory opens without a temporary file.

#![allow(unsafe_code)]

use super::mf;
use crate::video::MediaStream;
use std::sync::{Mutex, MutexGuard};
use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER};
use windows::Win32::Media::MediaFoundation::{
    IMFAsyncCallback, IMFAsyncResult, IMFByteStream, IMFByteStream_Impl, MFBYTESTREAM_IS_READABLE,
    MFBYTESTREAM_IS_SEEKABLE, MFBYTESTREAM_SEEK_ORIGIN,
};
use windows::core::{BOOL, IUnknown, Ref, Result};

/// A read-only `IMFByteStream` over an in-memory [`MediaStream`].
#[windows::core::implement(IMFByteStream)]
pub(super) struct ByteStreamCom {
    stream: MediaStream,
    /// The cursor `Read` and `Seek` share. One lock covers reading at the cursor and moving it,
    /// so concurrent reads each start where the previous one ended.
    position: Mutex<u64>,
}

impl ByteStreamCom {
    pub(super) fn new(stream: MediaStream) -> Self {
        Self { stream, position: Mutex::new(0) }
    }

    fn cursor(&self) -> MutexGuard<'_, u64> {
        // A panic while holding the cursor leaves a whole position, so a poisoned lock is usable.
        self.position.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn position(&self) -> u64 {
        (*self.cursor()).min(self.stream.len())
    }

    /// Reads at the cursor into `dst` and advances it, returning the bytes read.
    fn read_at_cursor(&self, pb: *mut u8, cb: u32) -> Result<u32> {
        // A zero-byte read asks for nothing; `pb` may then be null (`from_raw_parts_mut` rejects
        // that even at length 0).
        if cb == 0 {
            return Ok(0);
        }
        if pb.is_null() {
            return Err(E_POINTER.into());
        }
        let len = self.stream.len();
        let mut position = self.cursor();
        let start = (*position).min(len);
        // SAFETY: the caller's contract guarantees `pb` is valid for `cb` writable bytes for
        // the duration of this call, and the slice never outlives it.
        let dst = unsafe { std::slice::from_raw_parts_mut(pb, cb as usize) };
        let read = self.stream.read_at(start, dst).map_err(windows::core::Error::from)?;
        *position = start.saturating_add(read as u64).min(len);
        Ok(read as u32)
    }
}

impl IMFByteStream_Impl for ByteStreamCom_Impl {
    fn GetCapabilities(&self) -> Result<u32> {
        Ok(MFBYTESTREAM_IS_READABLE | MFBYTESTREAM_IS_SEEKABLE)
    }

    fn GetLength(&self) -> Result<u64> {
        Ok(self.stream.len())
    }

    fn SetLength(&self, _: u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetCurrentPosition(&self) -> Result<u64> {
        Ok(self.position())
    }

    fn SetCurrentPosition(&self, qwposition: u64) -> Result<()> {
        *self.cursor() = qwposition.min(self.stream.len());
        Ok(())
    }

    fn IsEndOfStream(&self) -> Result<BOOL> {
        Ok(BOOL::from(self.position() >= self.stream.len()))
    }

    fn Read(&self, pb: *mut u8, cb: u32, pcbread: *mut u32) -> Result<()> {
        let read = self.read_at_cursor(pb, cb)?;
        if !pcbread.is_null() {
            // SAFETY: the caller's contract guarantees `pcbread` is a valid out-parameter for
            // this call, and this is its single write.
            unsafe { pcbread.write(read) };
        }
        Ok(())
    }

    fn BeginRead(&self, pb: *mut u8, cb: u32, pcallback: Ref<IMFAsyncCallback>, punkstate: Ref<IUnknown>) -> Result<()> {
        let read = self.read_at_cursor(pb, cb)?;
        let callback = pcallback.ok()?;
        let library = mf::library().map_err(|e| windows::core::Error::new(E_FAIL, e))?;
        // Media Foundation's caller ends the read with `GetState()` on this result expecting the
        // state object it passed here, so that object travels as the result's state and our byte
        // count as its object.
        let result = library.async_read_result(callback, punkstate.as_ref(), read).map_err(|e| windows::core::Error::new(E_FAIL, e))?;
        library.invoke(&result).map_err(|e| windows::core::Error::new(E_FAIL, e))
    }

    fn EndRead(&self, presult: Ref<IMFAsyncResult>) -> Result<u32> {
        let result = presult.ok()?;
        Ok(mf::async_read_bytes(result))
    }

    fn Write(&self, _: *const u8, _: u32) -> Result<u32> {
        Err(E_ACCESSDENIED.into())
    }

    fn BeginWrite(&self, _: *const u8, _: u32, _: Ref<IMFAsyncCallback>, _: Ref<IUnknown>) -> Result<()> {
        Err(E_ACCESSDENIED.into())
    }

    fn EndWrite(&self, _: Ref<IMFAsyncResult>) -> Result<u32> {
        Err(E_ACCESSDENIED.into())
    }

    fn Seek(&self, seekorigin: MFBYTESTREAM_SEEK_ORIGIN, llseekoffset: i64, _: u32) -> Result<u64> {
        let len = self.stream.len();
        let mut position = self.cursor();
        let base = match seekorigin.0 {
            0 => 0,          // msoBegin
            1 => *position,  // msoCurrent
            _ => return Err(E_INVALIDARG.into()),
        };
        let next = (base.min(i64::MAX as u64) as i64).saturating_add(llseekoffset).clamp(0, len.min(i64::MAX as u64) as i64);
        *position = next as u64;
        Ok(next as u64)
    }

    fn Flush(&self) -> Result<()> {
        Ok(())
    }

    fn Close(&self) -> Result<()> {
        Ok(())
    }
}
