//! Quarter-octave (`1.25x` above `128 KiB`) capacity reservation for large resting and index arenas.

const QUARTER_OCTAVE_THRESHOLD_BYTES: usize = 128 * 1024;
const QUARTER_OCTAVE_PAGE_BYTES: usize = 4096;

#[inline]
fn ceil_quarter_octave(n: usize) -> usize {
    if n <= 4 {
        return n;
    }
    let msb = (usize::BITS - 1) - n.leading_zeros();
    let step = 1usize << (msb - 2);
    let mask = step - 1;
    n.checked_add(mask).map_or(usize::MAX, |v| v & !mask)
}

/// Reserves capacity for at least `additional` more elements, keeping standard doubling below
/// `128 KiB` and stepping by 3-bit quarter-octave increments (`1.25x` at power-of-two boundaries,
/// rounded to `4096 B` page multiples) above `128 KiB`.
#[inline(always)]
pub(in crate::scene) fn reserve_quarter_octave<T>(v: &mut Vec<T>, additional: usize) {
    let elem_size = core::mem::size_of::<T>();
    if elem_size == 0 || additional == 0 {
        return;
    }
    if v.capacity().saturating_sub(v.len()) >= additional {
        return;
    }
    reserve_quarter_octave_slow(v, additional);
}

#[cold]
#[inline(never)]
fn reserve_quarter_octave_slow<T>(v: &mut Vec<T>, additional: usize) {
    let elem_size = core::mem::size_of::<T>();
    let len = v.len();
    let Some(needed) = len.checked_add(additional) else {
        v.reserve(additional);
        return;
    };
    let Some(needed_bytes) = needed.checked_mul(elem_size) else {
        v.reserve(additional);
        return;
    };
    if needed_bytes < QUARTER_OCTAVE_THRESHOLD_BYTES {
        v.reserve(additional);
        return;
    }
    let mut target = ceil_quarter_octave(needed);
    if let Some(raw_bytes) = target.checked_mul(elem_size)
        && let Some(aligned_bytes) = raw_bytes
            .checked_add(QUARTER_OCTAVE_PAGE_BYTES - 1)
            .map(|b| b & !(QUARTER_OCTAVE_PAGE_BYTES - 1))
    {
        let aligned_elems = aligned_bytes / elem_size;
        if aligned_elems > target {
            target = aligned_elems;
        }
    }
    let target = target.max(needed);
    let extra = target - len;
    if v.try_reserve_exact(extra).is_err() {
        v.reserve_exact(additional);
    }
}
