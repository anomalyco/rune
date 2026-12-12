//! Bounded streaming latest-frontier request coalescer allowing at most 1 in-flight request plus
//! 1 latest-source replacement slot per [`JobKey`] (`FenceId` or `Lookup` hash).

use std::collections::HashMap;

use crate::FenceId;

/// Maximum concurrent tracked keys in [`LatestCoalescer`].
pub(crate) const MAX_COALESCER_SLOTS: usize = 64;

/// Coalescing key separating per-fence streaming jobs from standalone scene lookups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum JobKey {
    Fence(FenceId),
    Scene(u64),
}

/// Per-key state holding strictly at most 1 in-flight request + 1 latest-source replacement slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SlotState<P> {
    InFlight {
        req_id: u32,
        content_hash: u64,
        payload: P,
    },
    InFlightWithLatest {
        req_id: u32,
        content_hash: u64,
        payload: P,
        next_hash: u64,
        next_payload: P,
    },
}

impl<P> SlotState<P> {
    fn req_id(&self) -> u32 {
        match self {
            Self::InFlight { req_id, .. } | Self::InFlightWithLatest { req_id, .. } => *req_id,
        }
    }

    fn payload(&self) -> &P {
        match self {
            Self::InFlight { payload, .. } | Self::InFlightWithLatest { payload, .. } => payload,
        }
    }

    fn payload_mut(&mut self) -> &mut P {
        match self {
            Self::InFlight { payload, .. } | Self::InFlightWithLatest { payload, .. } => payload,
        }
    }
}

/// Outcome of submitting a render request to [`LatestCoalescer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubmitOutcome {
    DispatchNow { req_id: u32 },
    CoalescedLatest,
    AlreadyPending,
    RejectedFull,
}

/// Outcome of completing an in-flight request in [`LatestCoalescer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompleteOutcome<P> {
    pub(crate) key: JobKey,
    pub(crate) finished: P,
    pub(crate) next_dispatch: Option<u32>,
}

/// Bounded streaming latest-frontier coalescer.
#[derive(Debug)]
pub(crate) struct LatestCoalescer<P> {
    slots: HashMap<JobKey, SlotState<P>>,
    by_req: HashMap<u32, JobKey>,
    next_req_id: u32,
}

impl<P> Default for LatestCoalescer<P> {
    fn default() -> Self {
        Self {
            slots: HashMap::new(),
            by_req: HashMap::new(),
            next_req_id: 0,
        }
    }
}

#[allow(dead_code)]
impl<P> LatestCoalescer<P> {
    fn alloc_req_id(&mut self) -> u32 {
        loop {
            self.next_req_id = self.next_req_id.wrapping_add(1);
            if self.next_req_id == 0 {
                self.next_req_id = 1;
            }
            if !self.by_req.contains_key(&self.next_req_id) {
                return self.next_req_id;
            }
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn slot(&self, key: JobKey) -> Option<&SlotState<P>> {
        self.slots.get(&key)
    }

    pub(crate) fn submit(&mut self, key: JobKey, content_hash: u64, payload: P) -> SubmitOutcome {
        if let Some(existing) = self.slots.remove(&key) {
            match existing {
                SlotState::InFlight {
                    req_id,
                    content_hash: cur_hash,
                    payload: cur_payload,
                } => {
                    if cur_hash == content_hash {
                        self.slots.insert(
                            key,
                            SlotState::InFlight {
                                req_id,
                                content_hash: cur_hash,
                                payload: cur_payload,
                            },
                        );
                        return SubmitOutcome::AlreadyPending;
                    }
                    self.slots.insert(
                        key,
                        SlotState::InFlightWithLatest {
                            req_id,
                            content_hash: cur_hash,
                            payload: cur_payload,
                            next_hash: content_hash,
                            next_payload: payload,
                        },
                    );
                    return SubmitOutcome::CoalescedLatest;
                }
                SlotState::InFlightWithLatest {
                    req_id,
                    content_hash: cur_hash,
                    payload: cur_payload,
                    next_hash,
                    next_payload,
                } => {
                    if next_hash == content_hash {
                        self.slots.insert(
                            key,
                            SlotState::InFlightWithLatest {
                                req_id,
                                content_hash: cur_hash,
                                payload: cur_payload,
                                next_hash,
                                next_payload,
                            },
                        );
                        return SubmitOutcome::AlreadyPending;
                    }
                    if cur_hash == content_hash {
                        self.slots.insert(
                            key,
                            SlotState::InFlight {
                                req_id,
                                content_hash: cur_hash,
                                payload: cur_payload,
                            },
                        );
                        return SubmitOutcome::AlreadyPending;
                    }
                    self.slots.insert(
                        key,
                        SlotState::InFlightWithLatest {
                            req_id,
                            content_hash: cur_hash,
                            payload: cur_payload,
                            next_hash: content_hash,
                            next_payload: payload,
                        },
                    );
                    return SubmitOutcome::CoalescedLatest;
                }
            }
        }
        if self.slots.len() >= MAX_COALESCER_SLOTS {
            return SubmitOutcome::RejectedFull;
        }
        let req_id = self.alloc_req_id();
        self.by_req.insert(req_id, key);
        self.slots.insert(
            key,
            SlotState::InFlight {
                req_id,
                content_hash,
                payload,
            },
        );
        SubmitOutcome::DispatchNow { req_id }
    }

    pub(crate) fn in_flight(&self, req_id: u32) -> Option<(JobKey, &P)> {
        let &key = self.by_req.get(&req_id)?;
        let slot = self.slots.get(&key)?;
        (slot.req_id() == req_id).then(|| (key, slot.payload()))
    }

    pub(crate) fn in_flight_mut(&mut self, req_id: u32) -> Option<(JobKey, &mut P)> {
        let &key = self.by_req.get(&req_id)?;
        let slot = self.slots.get_mut(&key)?;
        (slot.req_id() == req_id).then(|| (key, slot.payload_mut()))
    }

    /// Re-tags an active in-flight job with a fresh `req_id` when continuing a
    /// `REPLY_NEED_MEASURES` -> `OP_SUPPLY_AND_RENDER` exchange so duplicate/late frames from
    /// earlier rounds are ignored.
    pub(crate) fn advance_req_id(&mut self, old_req_id: u32) -> Option<u32> {
        let key = self.by_req.remove(&old_req_id)?;
        let new_req_id = self.alloc_req_id();
        if let Some(slot) = self.slots.get_mut(&key) {
            match slot {
                SlotState::InFlight { req_id, .. }
                | SlotState::InFlightWithLatest { req_id, .. } => *req_id = new_req_id,
            }
            self.by_req.insert(new_req_id, key);
            Some(new_req_id)
        } else {
            None
        }
    }

    pub(crate) fn complete(&mut self, req_id: u32) -> Option<CompleteOutcome<P>> {
        let key = self.by_req.remove(&req_id)?;
        let existing = self.slots.remove(&key)?;
        match existing {
            SlotState::InFlight { payload, .. } => Some(CompleteOutcome {
                key,
                finished: payload,
                next_dispatch: None,
            }),
            SlotState::InFlightWithLatest {
                payload,
                next_hash,
                next_payload,
                ..
            } => {
                let next_req_id = self.alloc_req_id();
                self.by_req.insert(next_req_id, key);
                self.slots.insert(
                    key,
                    SlotState::InFlight {
                        req_id: next_req_id,
                        content_hash: next_hash,
                        payload: next_payload,
                    },
                );
                Some(CompleteOutcome {
                    key,
                    finished: payload,
                    next_dispatch: Some(next_req_id),
                })
            }
        }
    }

    /// Removes only the active in-flight job matching `req_id`, returning its key and payload
    /// (dropping any unstarted replacement for that same key while leaving all sibling keys intact).
    pub(crate) fn take_by_req_id(&mut self, req_id: u32) -> Option<(JobKey, P)> {
        let key = self.by_req.remove(&req_id)?;
        let existing = self.slots.remove(&key)?;
        match existing {
            SlotState::InFlight { payload, .. } | SlotState::InFlightWithLatest { payload, .. } => {
                Some((key, payload))
            }
        }
    }

    pub(crate) fn forget(&mut self, key: JobKey) -> Option<u32> {
        let existing = self.slots.remove(&key)?;
        let req_id = existing.req_id();
        self.by_req.remove(&req_id);
        Some(req_id)
    }

    pub(crate) fn all_in_flight_ids(&self) -> Vec<u32> {
        self.by_req.keys().copied().collect()
    }

    /// Removes all tracked slots and returns only the active in-flight payloads (dropping any
    /// unstarted latest-source replacements so they can re-submit cleanly on a fresh Worker).
    pub(crate) fn drain_in_flight_only(&mut self) -> Vec<(JobKey, P)> {
        self.by_req.clear();
        self.slots
            .drain()
            .map(|(k, s)| match s {
                SlotState::InFlight { payload, .. }
                | SlotState::InFlightWithLatest { payload, .. } => (k, payload),
            })
            .collect()
    }

    pub(crate) fn clear(&mut self) -> usize {
        let n = self.slots.len();
        self.slots.clear();
        self.by_req.clear();
        n
    }
}
