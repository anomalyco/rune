//! In-place-size `prem` `iref` stripping for Apple `ImageIO` AVIF decoding.
#![deny(unsafe_code)]

use super::MAX_ENCODED_BYTES;

fn read_box_header(bytes: &[u8], pos: usize, limit: usize) -> Option<(usize, usize, [u8; 4])> {
    let head_end = pos.checked_add(8)?;
    if head_end > limit {
        return None;
    }
    let size32 = u32::from_be_bytes(bytes[pos..pos + 4].try_into().ok()?);
    let kind: [u8; 4] = bytes[pos + 4..head_end].try_into().ok()?;
    let (hdr, end) = match size32 {
        0 => (8, limit),
        1 => {
            let large_end = pos.checked_add(16)?;
            if large_end > limit {
                return None;
            }
            let size = usize::try_from(u64::from_be_bytes(
                bytes[head_end..large_end].try_into().ok()?,
            ))
            .ok()?;
            if size < 16 {
                return None;
            }
            (16, pos.checked_add(size)?)
        }
        n => {
            let size = usize::try_from(n).ok()?;
            if size < 8 {
                return None;
            }
            (8, pos.checked_add(size)?)
        }
    };
    (end <= limit).then_some((hdr, end, kind))
}

/// Removes `prem` entries from the first `meta` box's `iref` and fills the reclaimed bytes right
/// after `iref` with a `free` box of the exact same length so `meta`'s size and every `iloc` and
/// `mdat` byte offset stay unchanged. Returns `None` when `bytes` exceeds
/// `max_bytes.min(MAX_ENCODED_BYTES)`.
pub(super) fn strip_prem_iref(bytes: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    if bytes.len() > max_bytes.min(MAX_ENCODED_BYTES) {
        return None;
    }
    let mut pos = 0;
    while pos < bytes.len() {
        let (meta_hdr, meta_end, kind) = read_box_header(bytes, pos, bytes.len())?;
        if kind != *b"meta" {
            pos = meta_end;
            continue;
        }
        let mut cpos = pos.checked_add(meta_hdr)?.checked_add(4)?;
        if cpos > meta_end {
            return None;
        }
        while cpos < meta_end {
            let (iref_hdr, iref_end, ckind) = read_box_header(bytes, cpos, meta_end)?;
            if ckind != *b"iref" {
                cpos = iref_end;
                continue;
            }
            let body_start = cpos.checked_add(iref_hdr)?.checked_add(4)?;
            if body_start > iref_end {
                return None;
            }
            let mut kept = Vec::new();
            let mut removed = 0usize;
            let mut rpos = body_start;
            while rpos < iref_end {
                let (_, rend, rkind) = read_box_header(bytes, rpos, iref_end)?;
                if rkind == *b"prem" {
                    removed = removed.checked_add(rend - rpos)?;
                } else {
                    kept.push(rpos..rend);
                }
                rpos = rend;
            }
            if removed < 8 {
                return None;
            }
            let new_iref_size = (iref_end - cpos).checked_sub(removed)?;
            let mut out = Vec::new();
            out.try_reserve_exact(bytes.len()).ok()?;
            out.extend_from_slice(bytes);
            if iref_hdr == 8 {
                let sz32 = u32::try_from(new_iref_size).ok()?;
                out[cpos..cpos + 4].copy_from_slice(&sz32.to_be_bytes());
            } else {
                out[cpos + 8..cpos + 16].copy_from_slice(&(new_iref_size as u64).to_be_bytes());
            }
            let mut wpos = body_start;
            for range in kept {
                let len = range.len();
                out[wpos..wpos + len].copy_from_slice(&bytes[range]);
                wpos += len;
            }
            if let Ok(rem32) = u32::try_from(removed) {
                out[wpos..wpos + 4].copy_from_slice(&rem32.to_be_bytes());
                out[wpos + 4..wpos + 8].copy_from_slice(b"free");
                out[wpos + 8..iref_end].fill(0);
            } else {
                out[wpos..wpos + 4].copy_from_slice(&1u32.to_be_bytes());
                out[wpos + 4..wpos + 8].copy_from_slice(b"free");
                out[wpos + 8..wpos + 16].copy_from_slice(&(removed as u64).to_be_bytes());
                out[wpos + 16..iref_end].fill(0);
            }
            return Some(out);
        }
        return None;
    }
    None
}
