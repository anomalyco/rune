//! Inline FIFO storage for 1–2 `u64` callback IDs or drawable sequences with zero heap allocation
//! in the common steady state, spilling to a `VecDeque` only under deeper queueing.

use std::collections::VecDeque;

use super::PresentedOutcome;

/// Inline FIFO storage for up to 2 `u64` IDs or drawable sequences with zero heap allocation in
/// the common 1–2 entry steady state, spilling to a `VecDeque` only under deeper queueing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct InlineU64s {
    len: u8,
    inline: [u64; 2],
    overflow: Option<VecDeque<u64>>,
}

impl InlineU64s {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            len: 0,
            inline: [0; 2],
            overflow: None,
        }
    }

    #[inline]
    pub(crate) const fn from_one(v: u64) -> Self {
        Self {
            len: 1,
            inline: [v, 0],
            overflow: None,
        }
    }

    #[inline]
    pub(crate) fn from_vec(v: Vec<u64>) -> Self {
        match v.as_slice() {
            [] => Self::new(),
            [a] => Self::from_one(*a),
            [a, b] => Self {
                len: 2,
                inline: [*a, *b],
                overflow: None,
            },
            _ => Self {
                len: 0,
                inline: [0; 2],
                overflow: Some(VecDeque::from(v)),
            },
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0 && self.overflow.as_ref().is_none_or(VecDeque::is_empty)
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.overflow
            .as_ref()
            .map_or(usize::from(self.len), VecDeque::len)
    }

    #[inline]
    pub(crate) fn contains(&self, v: &u64) -> bool {
        if let Some(ov) = &self.overflow {
            ov.contains(v)
        } else {
            self.inline[..usize::from(self.len)].contains(v)
        }
    }

    #[inline]
    pub(crate) fn push_back(&mut self, v: u64) {
        if let Some(ov) = &mut self.overflow {
            ov.push_back(v);
        } else if (self.len as usize) < self.inline.len() {
            self.inline[usize::from(self.len)] = v;
            self.len += 1;
        } else {
            let mut ov = VecDeque::with_capacity(4);
            ov.push_back(self.inline[0]);
            ov.push_back(self.inline[1]);
            ov.push_back(v);
            self.len = 0;
            self.overflow = Some(ov);
        }
    }

    #[inline]
    pub(crate) fn pop_front(&mut self) -> Option<u64> {
        if let Some(ov) = &mut self.overflow {
            ov.pop_front()
        } else if self.len == 0 {
            None
        } else {
            let first = self.inline[0];
            self.inline[0] = self.inline[1];
            self.len -= 1;
            Some(first)
        }
    }

    #[inline]
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(u64) -> bool) {
        if let Some(ov) = &mut self.overflow {
            ov.retain(|&v| keep(v));
        } else {
            let mut w = 0usize;
            for r in 0..usize::from(self.len) {
                if keep(self.inline[r]) {
                    self.inline[w] = self.inline[r];
                    w += 1;
                }
            }
            self.len = w as u8;
        }
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.len = 0;
        if let Some(ov) = &mut self.overflow {
            ov.clear();
        }
    }

    #[cfg(any(test, target_os = "windows", target_os = "macos"))]
    #[inline]
    pub(crate) fn for_each(&self, mut f: impl FnMut(u64)) {
        if let Some(ov) = &self.overflow {
            for &v in ov {
                f(v);
            }
        } else {
            for &v in &self.inline[..usize::from(self.len)] {
                f(v);
            }
        }
    }

    #[inline]
    pub(crate) fn extend_outcomes(
        self,
        outcome: PresentedOutcome,
        out: &mut Vec<(u64, PresentedOutcome)>,
    ) {
        if let Some(ov) = self.overflow {
            out.extend(ov.into_iter().map(|id| (id, outcome)));
        } else {
            for &id in &self.inline[..usize::from(self.len)] {
                out.push((id, outcome));
            }
        }
    }

    #[inline]
    pub(crate) fn into_vec(self) -> Vec<u64> {
        if let Some(ov) = self.overflow {
            ov.into()
        } else {
            self.inline[..usize::from(self.len)].to_vec()
        }
    }
}