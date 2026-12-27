//! DX12 PSO serialization policy: hold [`DX12_PSO_LOCK`] only for pipelines containing DXBC
//! (SM 4.x/5.x) or unrecognized shader containers so `dxilconv.dll` never runs concurrently, while
//! allowing pure-DXIL (SM 6.x) graphics and compute pipelines to compile in parallel across threads.

use std::sync::Mutex;

/// FourCC container magic shared by FXC DXBC and DXC DXIL containers (`"DXBC"`).
const DXBC_MAGIC: &[u8; 4] = b"DXBC";
/// Fixed DXBC container header size in bytes (magic + 16-byte hash + version + size + chunk count).
const DXBC_HEADER_LEN: usize = 32;

/// FourCC chunk identifier for DXIL program bytecode (SM 6.x).
const DXIL_FOURCC: &[u8; 4] = b"DXIL";
/// FourCC chunk identifiers for legacy DXBC shader bytecode (SM 4.0 / 5.0 / 5.1) that D3D12
/// converts via `dxilconv.dll`.
const SHDR_FOURCC: &[u8; 4] = b"SHDR";
const SHEX_FOURCC: &[u8; 4] = b"SHEX";

/// Size of `DxilProgramHeader` (`ProgramVersion` + `SizeInUint32` + `DxilBitcodeHeader`).
const DXIL_PROGRAM_HEADER_LEN: usize = 24;
/// Byte offset of `DxilBitcodeHeader` within `DxilProgramHeader`.
const DXIL_BITCODE_HEADER_OFFSET: usize = 8;
/// Minimum `BitcodeOffset` value (`sizeof(DxilBitcodeHeader)`).
const DXIL_BITCODE_HEADER_LEN: usize = 16;

/// Process-wide serialization lock around raw `ID3D12Device::CreateGraphicsPipelineState` and
/// `CreateComputePipelineState` FFI calls when any shader stage uses DXBC bytecode.
///
/// Prevents the `dxilconv.dll+0xB28E5` LLVM `ManagedStatic<PassRegistry>` `DenseMap` concurrent
/// initialization crash when multiple threads convert DXBC pipelines simultaneously. Pure-DXIL
/// (SM 6.x) pipelines bypass `dxilconv.dll` and do not acquire this lock.
pub static DX12_PSO_LOCK: Mutex<()> = Mutex::new(());

#[inline]
fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get(offset..end)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Validates a `DXIL` chunk payload against `DxilProgramHeader` / `DxilBitcodeHeader` bounds.
fn is_valid_dxil_part(payload: &[u8]) -> bool {
    if payload.len() < DXIL_PROGRAM_HEADER_LEN {
        return false;
    }
    if &payload[DXIL_BITCODE_HEADER_OFFSET..DXIL_BITCODE_HEADER_OFFSET + 4] != DXIL_FOURCC {
        return false;
    }
    let Some(bitcode_offset) = read_u32_le(payload, 16).and_then(|n| usize::try_from(n).ok()) else {
        return false;
    };
    let Some(bitcode_size) = read_u32_le(payload, 20).and_then(|n| usize::try_from(n).ok()) else {
        return false;
    };
    if bitcode_offset < DXIL_BITCODE_HEADER_LEN || bitcode_size == 0 {
        return false;
    }
    let Some(bitcode_end) = DXIL_BITCODE_HEADER_OFFSET
        .checked_add(bitcode_offset)
        .and_then(|n| n.checked_add(bitcode_size))
    else {
        return false;
    };
    bitcode_end <= payload.len()
}

/// Returns `true` when `bytes` is a well-formed DXBC container carrying a valid `DXIL` program
/// part and no legacy `SHDR`/`SHEX` DXBC bytecode parts.
///
/// Returns `false` conservatively for DXBC shaders, hybrid containers, or any malformed/truncated
/// bytecode so callers fall back to holding [`DX12_PSO_LOCK`].
pub(crate) fn is_dxil_container(bytes: &[u8]) -> bool {
    if bytes.len() < DXBC_HEADER_LEN || &bytes[..4] != DXBC_MAGIC {
        return false;
    }
    let Some(chunk_count) = read_u32_le(bytes, 28).and_then(|n| usize::try_from(n).ok()) else {
        return false;
    };
    let Some(table_end) = chunk_count.checked_mul(4).and_then(|n| DXBC_HEADER_LEN.checked_add(n))
    else {
        return false;
    };
    if table_end > bytes.len() {
        return false;
    }
    let mut has_dxil = false;
    for i in 0..chunk_count {
        let Some(chunk_off) =
            read_u32_le(bytes, DXBC_HEADER_LEN + i * 4).and_then(|n| usize::try_from(n).ok())
        else {
            return false;
        };
        if chunk_off < table_end {
            return false;
        }
        let Some(header_end) = chunk_off.checked_add(8) else {
            return false;
        };
        let Some(fourcc) = bytes.get(chunk_off..chunk_off + 4) else {
            return false;
        };
        let Some(chunk_len) =
            read_u32_le(bytes, chunk_off + 4).and_then(|n| usize::try_from(n).ok())
        else {
            return false;
        };
        let Some(chunk_end) = header_end.checked_add(chunk_len) else {
            return false;
        };
        let Some(payload) = bytes.get(header_end..chunk_end) else {
            return false;
        };
        if fourcc == SHDR_FOURCC || fourcc == SHEX_FOURCC {
            return false;
        }
        if fourcc == DXIL_FOURCC {
            if !is_valid_dxil_part(payload) {
                return false;
            }
            has_dxil = true;
        }
    }
    has_dxil
}

/// Returns `true` when creating a graphics pipeline with `vs_bytes` and optional `fs_bytes`
/// requires [`DX12_PSO_LOCK`] (at least one stage is not pure DXIL).
#[inline]
pub(crate) fn graphics_pipeline_needs_pso_lock(vs_bytes: &[u8], fs_bytes: Option<&[u8]>) -> bool {
    !(is_dxil_container(vs_bytes) && fs_bytes.is_none_or(is_dxil_container))
}

/// Returns `true` when creating a compute pipeline with `cs_bytes` requires [`DX12_PSO_LOCK`]
/// (the stage is not pure DXIL).
#[inline]
pub(crate) fn compute_pipeline_needs_pso_lock(cs_bytes: &[u8]) -> bool {
    !is_dxil_container(cs_bytes)
}

/// Runs `f` while holding `lock` only when `needs_lock` is `true`.
#[inline]
pub(crate) fn with_pso_lock_on<T>(lock: &Mutex<()>, needs_lock: bool, f: impl FnOnce() -> T) -> T {
    let _guard = needs_lock.then(|| lock.lock().unwrap_or_else(|e| e.into_inner()));
    f()
}

/// Runs `f` while holding [`DX12_PSO_LOCK`] only when `needs_lock` is `true`.
#[inline]
pub(crate) fn with_pso_lock<T>(needs_lock: bool, f: impl FnOnce() -> T) -> T {
    with_pso_lock_on(&DX12_PSO_LOCK, needs_lock, f)
}

#[cfg(test)]
#[path = "pso_lock_tests.rs"]
mod tests;
