//! OpenType `Coverage` and `ClassDef` table lookups (formats 1 and 2).

use core::cmp::Ordering;

use crate::be::{GlyphId, slice_at, u16_at};

#[inline]
const fn be_u16(hi: u8, lo: u8) -> u16 {
    u16::from_be_bytes([hi, lo])
}

/// Binary-searches sorted format 2 range records (`[start, end, value]` big-endian `u16` triples)
/// with an `O(1)` endpoint check to reject out-of-range glyphs immediately.
#[inline]
fn find_range(ranges: &[[u8; 6]], gid: u16) -> Option<[u8; 6]> {
    let first = ranges.first()?;
    let last = ranges.last()?;
    if gid < be_u16(first[0], first[1]) || gid > be_u16(last[2], last[3]) {
        return None;
    }
    let mut lo = 0usize;
    let mut hi = ranges.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if be_u16(ranges[mid][2], ranges[mid][3]) < gid {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let &rec = ranges.get(lo)?;
    (gid >= be_u16(rec[0], rec[1])).then_some(rec)
}

/// Looks up `gid` inside an OpenType `Coverage` table (formats 1 and 2).
#[inline]
pub(crate) fn coverage_index(cov: &[u8], gid: GlyphId) -> Option<usize> {
    match u16_at(cov, 0)? {
        1 => {
            let count = usize::from(u16_at(cov, 2)?);
            let entries = slice_at(cov, 4, count.checked_mul(2)?)?.as_chunks::<2>().0;
            let first = u16::from_be_bytes(*entries.first()?);
            let last = u16::from_be_bytes(*entries.last()?);
            if gid.0 < first || gid.0 > last {
                return None;
            }
            let mut lo = 0usize;
            let mut hi = entries.len();
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                match u16::from_be_bytes(entries[mid]).cmp(&gid.0) {
                    Ordering::Less => lo = mid + 1,
                    Ordering::Greater => hi = mid,
                    Ordering::Equal => return Some(mid),
                }
            }
            None
        }
        2 => {
            let count = usize::from(u16_at(cov, 2)?);
            let ranges = slice_at(cov, 4, count.checked_mul(6)?)?.as_chunks::<6>().0;
            let rec = find_range(ranges, gid.0)?;
            let start = be_u16(rec[0], rec[1]);
            let start_idx = be_u16(rec[4], rec[5]);
            Some(usize::from(start_idx) + usize::from(gid.0 - start))
        }
        _ => None,
    }
}

/// Looks up the class value for `gid` inside an OpenType `ClassDef` table (formats 1 and 2).
#[inline]
pub(crate) fn class_def(cd: &[u8], gid: GlyphId) -> u16 {
    let Some(format) = u16_at(cd, 0) else {
        return 0;
    };
    match format {
        1 => {
            let (Some(start), Some(count)) = (u16_at(cd, 2), u16_at(cd, 4)) else {
                return 0;
            };
            let Some(delta) = gid.0.checked_sub(start) else {
                return 0;
            };
            if delta >= count {
                return 0;
            }
            u16_at(cd, 6 + usize::from(delta) * 2).unwrap_or(0)
        }
        2 => {
            let Some(ranges) = u16_at(cd, 2)
                .and_then(|c| usize::from(c).checked_mul(6))
                .and_then(|n| slice_at(cd, 4, n))
            else {
                return 0;
            };
            find_range(ranges.as_chunks::<6>().0, gid.0).map_or(0, |rec| be_u16(rec[4], rec[5]))
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::{class_def, coverage_index};
    use crate::be::GlyphId;

    #[test]
    fn coverage_and_class_def_boundaries() {
        let g = GlyphId;
        assert_eq!(coverage_index(&[], g(0)), None);
        assert_eq!(coverage_index(&[0, 1, 0, 0], g(0)), None);
        assert_eq!(coverage_index(&[0, 1, 0, 1, 0, 5], g(4)), None);
        assert_eq!(coverage_index(&[0, 1, 0, 1, 0, 5], g(5)), Some(0));
        assert_eq!(coverage_index(&[0, 1, 0, 1, 0, 5], g(6)), None);
        let c1 = [0, 1, 0, 3, 0, 2, 0, 10, 0xFF, 0xFF];
        assert_eq!(coverage_index(&c1, g(1)), None);
        assert_eq!(coverage_index(&c1, g(2)), Some(0));
        assert_eq!(coverage_index(&c1, g(5)), None);
        assert_eq!(coverage_index(&c1, g(10)), Some(1));
        assert_eq!(coverage_index(&c1, g(u16::MAX)), Some(2));
        assert_eq!(coverage_index(&c1[..9], g(2)), None);
        assert_eq!(coverage_index(&[0, 1, 0, 2, 0, 9, 0, 1], g(5)), None);

        assert_eq!(coverage_index(&[0, 2, 0, 0], g(0)), None);
        let c2 = [0, 2, 0, 1, 0, 10, 0, 12, 0xFF, 0xFF];
        assert_eq!(coverage_index(&c2, g(9)), None);
        assert_eq!(coverage_index(&c2, g(12)), Some(65_537));
        assert_eq!(coverage_index(&c2, g(13)), None);
        assert_eq!(coverage_index(&[0, 2, 0, 1, 0, 9, 0, 3, 0, 0], g(5)), None);

        assert_eq!(class_def(&[], g(0)), 0);
        assert_eq!(class_def(&[0, 1, 0, 5, 0, 3, 0, 7, 0], g(5)), 7);
        assert_eq!(class_def(&[0, 1, 0, 5, 0, 3, 0, 7, 0], g(6)), 0);
        let cd2 = [0, 2, 0, 2, 0, 2, 0, 4, 0, 3, 0, 20, 0xFF, 0xFF, 0, 9];
        assert_eq!(class_def(&cd2, g(1)), 0);
        assert_eq!(class_def(&cd2, g(2)), 3);
        assert_eq!(class_def(&cd2, g(10)), 0);
        assert_eq!(class_def(&cd2, g(u16::MAX)), 9);
        assert_eq!(class_def(&cd2[..15], g(2)), 0);
        assert_eq!(class_def(&[0, 2, 0, 1, 0, 8, 0, 4, 0, 2], g(6)), 0);
    }
}
