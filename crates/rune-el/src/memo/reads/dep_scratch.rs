//! Zero-allocation scratch buffer for pull-validating selector dependencies.

const INLINE_DEP_CAP: usize = 8;
const POOLED_DEP_CAP: usize = 64;
const MAX_POOLED_DEP_VECS: usize = 4;

const MAX_POOLED_SCOPE_READS: usize = 4;
const MAX_SCOPE_READS_CAP: usize = 32;

rune_core::tls::thread_local! {
    static DEP_SCRATCH_POOL: std::cell::RefCell<Vec<Vec<crate::tracked::RecordedDep>>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static SCOPE_READS_POOL: std::cell::RefCell<Vec<Vec<super::Reads>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Pops a cleared `Scope::reads` stack vector from the bounded thread-local pool.
#[inline]
pub(in crate::memo) fn take_scope_reads() -> Vec<super::Reads> {
    SCOPE_READS_POOL
        .try_with(|pool| pool.try_borrow_mut().ok().and_then(|mut p| p.pop()))
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Clears and returns a `Scope::reads` stack vector to the bounded thread-local pool.
#[inline]
pub(in crate::memo) fn recycle_scope_reads(mut reads: Vec<super::Reads>) {
    for r in reads.drain(..) {
        super::recycle_reads(r);
    }
    if reads.capacity() == 0 || reads.capacity() > MAX_SCOPE_READS_CAP {
        return;
    }
    SCOPE_READS_POOL
        .try_with(|pool| {
            if let Ok(mut p) = pool.try_borrow_mut() && p.len() < MAX_POOLED_SCOPE_READS {
                p.push(reads);
            }
        })
        .ok();
}

/// Drops any pooled overflow validation buffers when a window enters idle rest.
#[doc(hidden)] pub fn trim_dep_scratch_pool() {
    DEP_SCRATCH_POOL
        .try_with(|pool| {
            if let Ok(mut pool) = pool.try_borrow_mut() {
                pool.clear();
                pool.shrink_to_fit();
            }
        })
        .ok();
    SCOPE_READS_POOL
        .try_with(|pool| {
            if let Ok(mut pool) = pool.try_borrow_mut() {
                pool.clear();
                pool.shrink_to_fit();
            }
        })
        .ok();
    crate::el::virtual_rows::RowSource::trim_rc_pool();
}

fn take_pooled_dep_vec(needed: usize) -> Vec<crate::tracked::RecordedDep> {
    let mut vec = DEP_SCRATCH_POOL
        .try_with(|pool| pool.try_borrow_mut().ok().and_then(|mut p| p.pop()))
        .ok()
        .flatten()
        .unwrap_or_default();
    vec.clear();
    if vec.capacity() < needed {
        vec.reserve(needed);
    }
    vec
}

/// Zero-allocation scratch buffer for pull-validating [`Selector`](crate::Selector) dependencies
/// outside the `SCOPES` borrow.
///
/// Starts as `Empty` (a single tag write on the fast path), holds up to `INLINE_DEP_CAP` edges
/// inline on the stack with zero heap allocations, and spills into a bounded thread-local pool
/// (at most `MAX_POOLED_DEP_VECS` buffers capped at `POOLED_DEP_CAP` entries each) for larger
/// dependency lists. Dropping immediately clears every `Weak` edge and returns pooled storage,
/// even during unwinding.
#[doc(hidden)] pub enum DepScratch {
    Empty,
    Inline {
        buf: [Option<crate::tracked::RecordedDep>; INLINE_DEP_CAP],
        len: usize,
    },
    Heap(Vec<crate::tracked::RecordedDep>),
}

impl DepScratch {
    #[inline]
    #[doc(hidden)] pub fn extend_from_slice(&mut self, slice: &[crate::tracked::RecordedDep]) {
        if slice.is_empty() {
            return;
        }
        match self {
            Self::Empty if slice.len() <= INLINE_DEP_CAP => {
                let mut buf = [const { None }; INLINE_DEP_CAP];
                for (slot, dep) in buf.iter_mut().zip(slice.iter()) {
                    *slot = Some(dep.clone());
                }
                *self = Self::Inline { buf, len: slice.len() };
            }
            Self::Empty => {
                let mut vec = take_pooled_dep_vec(slice.len());
                vec.extend_from_slice(slice);
                *self = Self::Heap(vec);
            }
            Self::Inline { buf, len } if *len + slice.len() <= INLINE_DEP_CAP => {
                for dep in slice {
                    buf[*len] = Some(dep.clone());
                    *len += 1;
                }
            }
            Self::Inline { buf, len } => {
                let needed = *len + slice.len();
                let mut vec = take_pooled_dep_vec(needed);
                for slot in &mut buf[..*len] {
                    if let Some(dep) = slot.take() {
                        vec.push(dep);
                    }
                }
                vec.extend_from_slice(slice);
                *self = Self::Heap(vec);
            }
            Self::Heap(vec) => vec.extend_from_slice(slice),
        }
    }

    /// Pull-validates dependencies strictly in first-read order, returning the first mismatch
    /// `(selector_id, recorded_rev)` if any.
    #[doc(hidden)] pub fn find_missed(&self) -> Option<(u64, u64)> {
        match self {
            Self::Empty => None,
            Self::Inline { buf, len } => buf[..*len]
                .iter()
                .flatten()
                .find(|d| !d.holds())
                .map(|d| (d.id(), d.rev())),
            Self::Heap(vec) => vec.iter().find(|d| !d.holds()).map(|d| (d.id(), d.rev())),
        }
    }
}

impl Drop for DepScratch {
    fn drop(&mut self) {
        if let Self::Heap(vec) = self {
            vec.clear();
            let cap = vec.capacity();
            if cap > 0 && cap <= POOLED_DEP_CAP {
                let recycled = std::mem::take(vec);
                DEP_SCRATCH_POOL
                    .try_with(|pool| {
                        if let Ok(mut pool) = pool.try_borrow_mut()
                            && pool.len() < MAX_POOLED_DEP_VECS
                        {
                            pool.push(recycled);
                        }
                    })
                    .ok();
            }
        }
    }
}
