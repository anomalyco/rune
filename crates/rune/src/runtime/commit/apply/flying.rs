//! O(1) lookup index over active `motion.flying` entries (`(NodeId, MRect)`) for one `apply` pass,
//! avoiding `O(N × F)` linear scans across `clean_apply_spans`, `apply`, and `exits`.
use super::super::*;

const INLINE_CAP: usize = 8;

/// Indexed membership and first-position lookup for `MotionState::flying`.
/// Zero heap allocations when `flying.len() <= 8`, upgrading to `HashMap` for larger flight sets.
pub(in crate::runtime::commit) enum FlyingIndex {
    Empty,
    Inline {
        len: u8,
        ids: [NodeId; INLINE_CAP],
    },
    Map(HashMap<NodeId, usize>),
}

impl FlyingIndex {
    #[inline]
    pub(in crate::runtime::commit) fn new(flying: &[(NodeId, MRect)]) -> Self {
        let mut out = Self::Empty;
        out.rebuild(flying);
        out
    }

    pub(in crate::runtime::commit) fn rebuild(&mut self, flying: &[(NodeId, MRect)]) {
        if flying.is_empty() {
            *self = Self::Empty;
        } else if flying.len() <= INLINE_CAP {
            let mut ids = [NodeId(0); INLINE_CAP];
            for (dst, &(id, _)) in ids.iter_mut().zip(flying.iter()) {
                *dst = id;
            }
            *self = Self::Inline { len: flying.len() as u8, ids };
        } else {
            let mut map = match std::mem::replace(self, Self::Empty) {
                Self::Map(mut m) => {
                    m.clear();
                    m
                }
                _ => HashMap::default(),
            };
            map.reserve(flying.len());
            for (idx, &(id, _)) in flying.iter().enumerate() {
                map.entry(id).or_insert(idx);
            }
            *self = Self::Map(map);
        }
    }

    #[inline]
    pub(in crate::runtime::commit) fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    #[inline]
    pub(in crate::runtime::commit) fn contains(&self, id: NodeId) -> bool {
        match self {
            Self::Empty => false,
            Self::Inline { len, ids } => ids[..usize::from(*len)].contains(&id),
            Self::Map(map) => map.contains_key(&id),
        }
    }

    /// First index of `id` in `flying` (matching `flying.iter().position(|f| f.0 == id)`).
    #[inline]
    pub(in crate::runtime::commit) fn position(&self, id: NodeId) -> Option<usize> {
        match self {
            Self::Empty => None,
            Self::Inline { len, ids } => ids[..usize::from(*len)].iter().position(|&x| x == id),
            Self::Map(map) => map.get(&id).copied(),
        }
    }
}

#[cfg(test)]
#[path = "flying_tests.rs"]
mod tests;