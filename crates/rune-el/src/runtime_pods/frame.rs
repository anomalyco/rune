//! Pure frame-capture and `after_presented` callback queues shared between `rune-el` and `rune`.

#![forbid(unsafe_code)]

use std::collections::VecDeque;

use crate::frame::after_presented::{AfterPresentedFn, AfterPresentedRequest, PresentedOutcome};
use crate::frame::capture::{CaptureFn, CaptureKind, CaptureRequest};

/// One pending capture waiting for the next rendered frame.
#[derive(Clone, Copy, Debug)]
pub struct PendingCapture {
    pub id: u64,
    pub rect: Option<[f32; 4]>,
    pub kind: CaptureKind,
}

/// Per-runtime capture request queue and callback registry owned by `HostState`.
#[derive(Default)]
pub struct CaptureQueue {
    next_id: u64,
    pending: Vec<PendingCapture>,
    callbacks: Vec<(u64, CaptureFn)>,
}

impl CaptureQueue {
    pub fn enqueue(&mut self, request: CaptureRequest) {
        let Some((rect, kind, f)) = request.take() else {
            return;
        };
        self.enqueue_inner(rect, kind, f);
    }

    /// Enqueues a type-erased capture callback directly (used by `--inspect-socket`'s `snap`).
    pub fn enqueue_raw(&mut self, rect: Option<[f32; 4]>, kind: CaptureKind, callback: CaptureFn) {
        crate::el::used::mark_frame_capture();
        self.enqueue_inner(rect, kind, callback);
    }

    fn enqueue_inner(&mut self, rect: Option<[f32; 4]>, kind: CaptureKind, callback: CaptureFn) {
        self.next_id += 1;
        let id = self.next_id;
        self.pending.push(PendingCapture { id, rect, kind });
        self.callbacks.push((id, callback));
    }

    #[inline]
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn take_pending(&mut self) -> Vec<PendingCapture> {
        std::mem::take(&mut self.pending)
    }

    pub fn take_callback(&mut self, id: u64) -> Option<CaptureFn> {
        let i = self.callbacks.iter().position(|(cb_id, _)| *cb_id == id)?;
        Some(self.callbacks.remove(i).1)
    }

    /// Drains all unrendered pending entries and returns the ids of every still-unanswered
    /// callback (including in-flight readbacks) so a closing window answers every one once.
    pub fn take_all_unanswered_ids(&mut self) -> Vec<u64> {
        self.pending.clear();
        self.callbacks.iter().map(|(id, _)| *id).collect()
    }

    pub fn len_callbacks(&self) -> usize {
        self.callbacks.len()
    }

    pub fn clear(&mut self) {
        self.pending.clear();
        self.callbacks.clear();
    }
}

/// Inline FIFO storage for up to 2 `u64` IDs or drawable sequences with zero heap allocation in
/// the common 1–2 entry steady state, spilling to a `VecDeque` only under deeper queueing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InlineU64s {
    len: u8,
    inline: [u64; 2],
    overflow: Option<VecDeque<u64>>,
}

impl InlineU64s {
    #[inline]
    pub const fn new() -> Self {
        Self {
            len: 0,
            inline: [0; 2],
            overflow: None,
        }
    }

    #[inline]
    pub const fn from_one(v: u64) -> Self {
        Self {
            len: 1,
            inline: [v, 0],
            overflow: None,
        }
    }

    #[inline]
    pub fn from_vec(v: Vec<u64>) -> Self {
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
    pub fn is_empty(&self) -> bool {
        self.len == 0 && self.overflow.as_ref().is_none_or(VecDeque::is_empty)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.overflow
            .as_ref()
            .map_or(usize::from(self.len), VecDeque::len)
    }

    #[inline]
    pub fn contains(&self, v: &u64) -> bool {
        if let Some(ov) = &self.overflow {
            ov.contains(v)
        } else {
            self.inline[..usize::from(self.len)].contains(v)
        }
    }

    #[inline]
    pub fn push_back(&mut self, v: u64) {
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
    pub fn pop_front(&mut self) -> Option<u64> {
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
    pub fn retain(&mut self, mut keep: impl FnMut(u64) -> bool) {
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
    pub fn clear(&mut self) {
        self.len = 0;
        if let Some(ov) = &mut self.overflow {
            ov.clear();
        }
    }

    #[inline]
    pub fn for_each(&self, mut f: impl FnMut(u64)) {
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
    pub fn extend_outcomes(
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
    pub fn into_vec(self) -> Vec<u64> {
        if let Some(ov) = self.overflow {
            ov.into()
        } else {
            self.inline[..usize::from(self.len)].to_vec()
        }
    }
}

/// Per-runtime queue of pending and in-flight `after_presented` callbacks owned by `HostState`.
#[derive(Default)]
pub struct AfterPresentedQueue {
    next_id: u64,
    pending: InlineU64s,
    callbacks: VecDeque<(u64, AfterPresentedFn)>,
}

impl AfterPresentedQueue {
    pub fn enqueue(&mut self, request: AfterPresentedRequest) {
        let Some(f) = request.take() else {
            return;
        };
        self.enqueue_fn(f);
    }

    pub fn enqueue_fn(&mut self, f: AfterPresentedFn) {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.pending.push_back(id);
        self.callbacks.push_back((id, f));
    }

    #[inline]
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Claims all pending callback IDs inline with zero heap allocation in the common case.
    #[inline]
    pub fn take_pending_inline(&mut self) -> InlineU64s {
        std::mem::take(&mut self.pending)
    }

    /// Claims all pending callback IDs for the frame about to be presented.
    pub fn take_pending(&mut self) -> Vec<u64> {
        self.take_pending_inline().into_vec()
    }

    pub fn take_callback(&mut self, id: u64) -> Option<AfterPresentedFn> {
        let pos = self.callbacks.iter().position(|(cb_id, _)| *cb_id == id)?;
        self.callbacks.remove(pos).map(|(_, f)| f)
    }

    /// Drains all unpresented pending entries and returns the IDs of every still-unanswered
    /// callback (pending and in-flight) so teardown answers every one once.
    pub fn take_all_unanswered_ids(&mut self) -> Vec<u64> {
        self.pending.clear();
        self.callbacks.iter().map(|(id, _)| *id).collect()
    }

    pub fn len_callbacks(&self) -> usize {
        self.callbacks.len()
    }

    pub fn clear(&mut self) {
        self.pending.clear();
        self.callbacks.clear();
    }
}
