//! Pure `RLP2` codec and run-list algebra for `platform::image_pages`.

use super::{Image, MAGIC, Runs};

/// Drops isolated 1-page runs that match a page probed by `away`, keeping any sampled page
/// whose immediate neighbor was also faulted by real launch activity. Expects `runs` to be
/// coalesced (`join(runs, 0)`).
#[doc(hidden)]
pub fn strip_isolated_samples(runs: &mut Runs, sampled: &mut Vec<u32>) {
    rune_core::sort::sort_u32(sampled);
    sampled.dedup();
    runs.retain(|&(first, len)| len > 1 || sampled.binary_search(&first).is_err());
}

/// Caps `runs` (sorted, disjoint) to at most `max_pages`, keeping the longest contiguous runs
/// first (tie-breaking by lower address) so dense hot clusters stay and isolated cold hits drop
/// first, then re-sorting in address order.
#[doc(hidden)]
pub fn cap_runs(mut runs: Runs, max_pages: u32) -> Runs {
    let total: u64 = runs.iter().map(|&(_, len)| u64::from(len)).sum();
    if total <= u64::from(max_pages) {
        return runs;
    }
    // Pack `(!len, first)` in place to sort descending by `len`, ascending by `first`.
    for run in &mut runs {
        *run = (!run.1, run.0);
    }
    rune_core::sort::sort_u32_pairs(&mut runs);
    let mut kept = Runs::new();
    let mut rem = max_pages;
    for (inv_len, first) in runs {
        if rem == 0 {
            break;
        }
        let take = (!inv_len).min(rem);
        kept.push((first, take));
        rem -= take;
    }
    rune_core::sort::sort_u32_pairs(&mut kept);
    kept
}

/// Symmetric difference in pages between two sorted, disjoint run lists.
#[doc(hidden)]
pub fn diff_pages(a: &[(u32, u32)], b: &[(u32, u32)]) -> u32 {
    let only_in = |left: &[(u32, u32)], right: &[(u32, u32)]| -> u32 {
        left.iter()
            .map(|&(first, pages)| {
                (first..first.saturating_add(pages))
                    .filter(|&p| !covers(right, p))
                    .count() as u32
            })
            .sum()
    };
    only_in(a, b).saturating_add(only_in(b, a))
}

fn covers(runs: &[(u32, u32)], page: u32) -> bool {
    let i = runs.partition_point(|&(first, _)| first <= page);
    i > 0 && page < runs[i - 1].0.saturating_add(runs[i - 1].1)
}

/// Appends a single resident `page` (in ascending order) to `runs`, extending the trailing run
/// when contiguous.
#[doc(hidden)]
pub fn push_page(runs: &mut Runs, page: u32) {
    match runs.last_mut() {
        Some((start, len)) if start.checked_add(*len) == Some(page) && *len < u32::MAX => *len += 1,
        _ => runs.push((page, 1)),
    }
}

/// `runs` sorted, with neighbours and near neighbours (at most `gap` pages apart) merged.
#[doc(hidden)]
pub fn join(mut runs: Runs, gap: u32) -> Runs {
    rune_core::sort::sort_u32_pairs(&mut runs);
    let mut out = Runs::with_capacity(runs.len());
    for (first, pages) in runs {
        match out.last_mut() {
            Some((start, len)) if first <= start.saturating_add(*len).saturating_add(gap) => {
                *len = (*len).max(first.saturating_add(pages) - *start);
            }
            _ => out.push((first, pages)),
        }
    }
    out
}

#[doc(hidden)]
pub fn encode(runs: &[(u32, u32)], image: &Image) -> Vec<u8> {
    let mut out = Vec::with_capacity(runs.len().saturating_mul(8).saturating_add(16));
    for word in [MAGIC, image.stamp, image.size, runs.len() as u32] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    for &(first, pages) in runs {
        out.extend_from_slice(&first.to_le_bytes());
        out.extend_from_slice(&pages.to_le_bytes());
    }
    out
}

/// Decodes an `RLP2` list when it matches `image` (`stamp` + `size`), is non-empty, bounded, and
/// well-formed, normalizing and capping it to `image.max_list_pages()`.
#[doc(hidden)]
pub fn decode(bytes: &[u8], image: &Image) -> Option<Runs> {
    let word = |i: usize| {
        bytes
            .get(i * 4..i * 4 + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    if word(0)? != MAGIC || word(1)? != image.stamp || word(2)? != image.size {
        return None;
    }
    let max_pages = image.max_list_pages();
    let count = word(3)? as usize;
    if count == 0 || count > max_pages as usize {
        return None;
    }
    let expected = count.checked_mul(8)?.checked_add(16)?;
    if bytes.len() != expected {
        return None;
    }
    let runs: Runs = (0..count)
        .map(|i| Some((word(4 + i * 2)?, word(5 + i * 2)?)))
        .map(|run| {
            run.filter(|&(first, len)| {
                len > 0 && first.checked_add(len).is_some_and(|end| end <= image.pages)
            })
        })
        .collect::<Option<_>>()?;
    Some(cap_runs(join(runs, 0), max_pages))
}
