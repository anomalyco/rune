//! Thread-local two-tier pool for non-secure [`InputSpec`] view snapshots.
//!
//! Keeps up to four small-field slots (`<= 512 KiB` each, `<= 1 MiB` total) for ordinary form
//! inputs alongside one isolated large-document slot (`512 KiB < cap <= 64 MiB`) so typing in
//! sibling Find/Search fields never evicts a warm multi-megabyte editor buffer (and vice versa).

use super::InputSpec;

const INPUT_SPEC_POOL_SMALL_SLOTS: usize = 4;
const MAX_INPUT_SPEC_POOL_SMALL_TEXT_CAP: usize = 512 * 1024;
const MAX_INPUT_SPEC_POOL_SMALL_TOTAL_BYTES: usize = 1024 * 1024;
const MAX_INPUT_SPEC_POOL_LARGE_TEXT_CAP: usize = 64 * 1024 * 1024;

/// Estimated allocation size of one `SharedBox<TextEdit>` (`RcInner`: strong + weak counters + value).
const TEXT_EDIT_RC_BYTES: usize =
    std::mem::size_of::<crate::edit::TextEdit>() + 2 * std::mem::size_of::<usize>();

/// Fixed heap bytes retained per parked `Box<InputSpec>` slot (excluding `edit.text`'s buffer).
const INPUT_SPEC_SLOT_BYTES: usize = std::mem::size_of::<InputSpec>() + TEXT_EDIT_RC_BYTES;

static INPUT_SPEC_POOL_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.el.input_pool");

struct InputSpecPool {
    small_slots: [Option<(u64, Box<InputSpec>)>; INPUT_SPEC_POOL_SMALL_SLOTS],
    large_slot: Option<(u64, Box<InputSpec>)>,
    next_evict: usize,
    lease: procwatch::Lease,
}

impl InputSpecPool {
    const fn new() -> Self {
        Self {
            small_slots: [None, None, None, None],
            large_slot: None,
            next_evict: 0,
            lease: procwatch::Lease::empty(&INPUT_SPEC_POOL_GAUGE),
        }
    }

    #[inline]
    fn small_text_cap_bytes(&self) -> usize {
        self.small_slots
            .iter()
            .flatten()
            .map(|(_, s)| s.edit.text.capacity())
            .sum()
    }

    #[inline]
    fn slot_bytes(spec: &InputSpec) -> usize {
        INPUT_SPEC_SLOT_BYTES.saturating_add(spec.edit.text.capacity())
    }

    #[inline]
    fn sync_lease(&mut self) {
        let small: usize = self
            .small_slots
            .iter()
            .flatten()
            .map(|(_, s)| Self::slot_bytes(s))
            .sum();
        let large: usize = self
            .large_slot
            .as_ref()
            .map_or(0, |(_, s)| Self::slot_bytes(s));
        self.lease.set(small.saturating_add(large));
    }
}

thread_local! {
    static INPUT_SPEC_POOL: std::cell::RefCell<InputSpecPool> =
        const { std::cell::RefCell::new(InputSpecPool::new()) };
    static INPUT_POOL_HOOKS_REGISTERED: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    #[cfg(any(test, feature = "test-helpers"))]
    static INPUT_POOL_HITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    #[cfg(any(test, feature = "test-helpers"))]
    static INPUT_POOL_MISSES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn ensure_input_pool_hooks_registered() {
    let registered = INPUT_POOL_HOOKS_REGISTERED
        .try_with(|c| c.replace(true))
        .unwrap_or(true);
    if !registered {
        rune_core::rest_hooks::register_thread_rest_hook(InputSpec::clear_pool);
        rune_core::rest_hooks::register_thread_trim_hook(InputSpec::clear_pool);
    }
}

impl InputSpec {
    fn take_pooled_raw(model_id: u64) -> Option<Box<Self>> {
        INPUT_SPEC_POOL
            .try_with(|cell| {
                let Ok(mut pool) = cell.try_borrow_mut() else {
                    return None;
                };
                let spec = if pool
                    .large_slot
                    .as_ref()
                    .is_some_and(|(id, _)| *id == model_id)
                {
                    pool.large_slot.take().map(|(_, spec)| spec)
                } else {
                    pool.small_slots
                        .iter_mut()
                        .find(|s| s.as_ref().is_some_and(|(id, _)| *id == model_id))
                        .and_then(Option::take)
                        .map(|(_, spec)| spec)
                }?;
                pool.sync_lease();
                Some(spec)
            })
            .ok()
            .flatten()
    }

    #[doc(hidden)] pub fn take_pooled(model_id: u64) -> Option<Box<Self>> {
        let taken = Self::take_pooled_raw(model_id);
        #[cfg(any(test, feature = "test-helpers"))]
        if taken.is_some() {
            INPUT_POOL_HITS.try_with(|c| c.set(c.get() + 1)).ok();
        } else {
            INPUT_POOL_MISSES.try_with(|c| c.set(c.get() + 1)).ok();
        }
        taken
    }

    #[doc(hidden)] pub fn evict_model_from_pool(model_id: u64) {
        drop(Self::take_pooled_raw(model_id));
    }

    #[doc(hidden)] pub fn recycle_box(model_id: u64, mut spec: Box<Self>) {
        if spec.edit.is_secure() || spec.secure {
            Self::evict_model_from_pool(model_id);
            return;
        }
        // Never clone a still-shared snapshot (or evict another parked slot) just to recycle it.
        if !spec.is_edit_unique() {
            return;
        }
        let cap = spec.edit.text.capacity();
        if cap > MAX_INPUT_SPEC_POOL_LARGE_TEXT_CAP || !spec.reset_for_pool() {
            Self::evict_model_from_pool(model_id);
            return;
        }
        let is_large = cap > MAX_INPUT_SPEC_POOL_SMALL_TEXT_CAP;
        ensure_input_pool_hooks_registered();
        let evicted = INPUT_SPEC_POOL.try_with(|cell| {
            let mut out: [Option<Box<Self>>; INPUT_SPEC_POOL_SMALL_SLOTS + 1] =
                [None, None, None, None, None];
            let Ok(mut pool) = cell.try_borrow_mut() else {
                out[0] = Some(spec);
                return out;
            };
            let mut n = 0usize;
            if pool
                .large_slot
                .as_ref()
                .is_some_and(|(id, _)| *id == model_id)
                && let Some((_, old)) = pool.large_slot.take()
            {
                out[n] = Some(old);
                n += 1;
            }
            for slot in &mut pool.small_slots {
                if slot.as_ref().is_some_and(|(id, _)| *id == model_id)
                    && let Some((_, old)) = slot.take()
                {
                    out[n] = Some(old);
                    n += 1;
                }
            }

            if is_large {
                if let Some((_, old)) = pool.large_slot.replace((model_id, spec)) {
                    out[n] = Some(old);
                }
            } else {
                if let Some(slot) = pool.small_slots.iter_mut().find(|s| s.is_none()) {
                    *slot = Some((model_id, spec));
                } else {
                    let idx = pool.next_evict % INPUT_SPEC_POOL_SMALL_SLOTS;
                    pool.next_evict = (idx + 1) % INPUT_SPEC_POOL_SMALL_SLOTS;
                    if let Some((_, old)) = pool.small_slots[idx].replace((model_id, spec)) {
                        out[n] = Some(old);
                        n += 1;
                    }
                }
                while pool.small_text_cap_bytes() > MAX_INPUT_SPEC_POOL_SMALL_TOTAL_BYTES
                    && n < out.len()
                {
                    let Some(drop_idx) = pool
                        .small_slots
                        .iter()
                        .enumerate()
                        .filter_map(|(i, s)| {
                            s.as_ref()
                                .filter(|(id, _)| *id != model_id)
                                .map(|(_, sp)| (i, sp.edit.text.capacity()))
                        })
                        .max_by_key(|&(_, cap)| cap)
                        .map(|(i, _)| i)
                    else {
                        break;
                    };
                    if let Some((_, old)) = pool.small_slots[drop_idx].take() {
                        out[n] = Some(old);
                        n += 1;
                    }
                }
            }
            pool.sync_lease();
            out
        });
        drop(evicted);
    }

    #[doc(hidden)]
    pub fn clear_pool() {
        let drained = INPUT_SPEC_POOL.try_with(|cell| {
            if let Ok(mut pool) = cell.try_borrow_mut() {
                let small = std::mem::take(&mut pool.small_slots);
                let large = pool.large_slot.take();
                pool.next_evict = 0;
                pool.lease.set(0);
                (small, large)
            } else {
                ([None, None, None, None], None)
            }
        });
        drop(drained);
    }

    #[doc(hidden)]
    pub fn pool_len() -> usize {
        INPUT_SPEC_POOL
            .try_with(|cell| {
                cell.try_borrow().map_or(0, |p| {
                    p.small_slots.iter().flatten().count() + usize::from(p.large_slot.is_some())
                })
            })
            .unwrap_or(0)
    }

    #[doc(hidden)]
    pub fn pool_leased_bytes() -> usize {
        INPUT_SPEC_POOL
            .try_with(|cell| cell.try_borrow().map_or(0, |p| p.lease.bytes()))
            .unwrap_or(0)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn pool_stats() -> (u64, u64) {
        (
            INPUT_POOL_HITS.try_with(std::cell::Cell::get).unwrap_or(0),
            INPUT_POOL_MISSES
                .try_with(std::cell::Cell::get)
                .unwrap_or(0),
        )
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn reset_pool_stats() {
        INPUT_POOL_HITS.try_with(|c| c.set(0)).ok();
        INPUT_POOL_MISSES.try_with(|c| c.set(0)).ok();
    }
}
