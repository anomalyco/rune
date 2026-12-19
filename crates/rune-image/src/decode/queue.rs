//! Native decode work queue: priority LIFO scheduling with periodic anti-starvation aging.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};

use crate::image::Input;
use crate::pixels;
use crate::{ImageLimits, State};

pub(crate) struct Ktx2LevelRegister {
    pub(crate) cache: Weak<Mutex<crate::cache::CacheEntries>>,
    pub(crate) path: PathBuf,
    pub(crate) limits: Option<ImageLimits>,
}

pub(crate) enum JobTarget {
    Image(Weak<State>),
    Pixels { target: pixels::WeakPixels, ticket: u64 },
    Reload(Arc<crate::GpuOnlyImage>),
}

pub(crate) struct Job {
    pub(crate) target: JobTarget,
    pub(crate) input: Input,
    pub(crate) svg_fonts: crate::cache::SvgFontSnapshot,
    pub(crate) waker: rune_core::Waker,
    pub(crate) ktx2_register: Option<Ktx2LevelRegister>,
}

/// Decoder threads for the process, at most one per core.
pub(crate) const DECODERS: usize = 4;
/// Straight RGBA images up to this many pixels (64 x 64) finish on the calling thread.
pub(crate) const INLINE_RGBA_PIXELS: u64 = 64 * 64;

/// The images waiting to decode, shared by every cache, and how many decoders are draining them.
/// A decoder is a task on Rune's shared threads (`task::spawn`) that decodes until none is left:
/// a session opening on several screenshots decodes them side by side, and with nothing to
/// decode no thread stays for it (each kept decoder thread held its stack and its allocator
/// pages for the process's life). Task threads reserve the stack `MAX_SVG_DEPTH` needs
/// (`rune_core::task`'s `STACK`).
pub(crate) enum DecodeWork {
    Job(Job),
    PublishTail(Weak<State>),
}

pub(super) struct QueuedWork {
    pub(super) work: DecodeWork,
    pub(super) enqueued_seq: u64,
}

/// Every 8th job pop selects the oldest live job so older visible entries cannot starve under
/// continuous scrolling, while the other 7 pops serve highest-recency LIFO viewport jobs first.
const AGING_INTERVAL: u64 = 8;

pub(crate) struct DecodeQueue {
    pub(super) pending: Vec<QueuedWork>,
    pub(super) workers: usize,
    pops: u64,
}

impl DecodeQueue {
    pub(crate) const fn new() -> Self {
        Self { pending: Vec::new(), workers: 0, pops: 0 }
    }

    pub(crate) fn push(&mut self, work: DecodeWork) -> u64 {
        if self.pending.is_empty() {
            self.pops = 0;
        }
        let seq = crate::next_request_seq();
        self.pending.push(QueuedWork { work, enqueued_seq: seq });
        seq
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(super) fn reset_aging_if_empty(&mut self) {
        if self.pending.is_empty() {
            self.pops = 0;
        }
    }

    /// Pops the next live work item: `PublishTail` always runs first; otherwise 7 of every 8 job
    /// pops take the highest-recency LIFO job (dynamically promoted via `State::touch_request_seq`)
    /// and every 8th job pop takes the oldest live job for anti-starvation. Cancelled entries and
    /// temporarily upgraded `Arc<State>` references are pushed into `dead` and `retired` so the
    /// caller drops them outside the queue mutex.
    pub(crate) fn pop_next(
        &mut self,
        dead: &mut Vec<DecodeWork>,
        retired: &mut Vec<Arc<State>>,
    ) -> Option<DecodeWork> {
        let oldest_turn = (self.pops.wrapping_add(1)) % AGING_INTERVAL == 0;
        let mut i = 0;
        let mut tail_idx: Option<usize> = None;
        let mut best_idx: Option<usize> = None;
        let mut best_key: (u64, u64) = (0, 0);
        while i < self.pending.len() {
            let enqueued = self.pending[i].enqueued_seq;
            match &self.pending[i].work {
                DecodeWork::PublishTail(weak) => {
                    if weak.strong_count() == 0 {
                        dead.push(self.pending.swap_remove(i).work);
                        continue;
                    }
                    if tail_idx.is_none() {
                        tail_idx = Some(i);
                    }
                }
                DecodeWork::Job(job) => {
                    let prio = match &job.target {
                        JobTarget::Image(weak) => weak.upgrade().map(|s| {
                            let seq = s.request_seq().max(enqueued);
                            retired.push(s);
                            seq
                        }),
                        JobTarget::Reload(handle) => {
                            handle.is_wanted().then(|| handle.request_seq_keeping(retired).max(enqueued))
                        }
                        JobTarget::Pixels { target, ticket } => {
                            target.is_current(*ticket).then_some(enqueued)
                        }
                    };
                    let Some(priority) = prio else {
                        dead.push(self.pending.swap_remove(i).work);
                        continue;
                    };
                    let key = (priority, enqueued);
                    let better = match best_idx {
                        None => true,
                        Some(_) if oldest_turn => key < best_key,
                        Some(_) => key > best_key,
                    };
                    if better {
                        best_idx = Some(i);
                        best_key = key;
                    }
                }
            }
            i += 1;
        }
        if let Some(idx) = tail_idx {
            return Some(self.pending.swap_remove(idx).work);
        }
        if let Some(idx) = best_idx {
            self.pops = self.pops.wrapping_add(1);
            return Some(self.pending.swap_remove(idx).work);
        }
        None
    }
}
