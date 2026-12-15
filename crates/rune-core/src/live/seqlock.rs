//! Lock-free-reader, non-blocking-writer seqlock for coherent multi-word [`Source`](super::Source)
//! payloads (`value`, `active`, `hold_ns`, and `op_seq`).
//!
//! Uses only standard `AtomicU64` operations and [`std::hint::spin_loop`] — never OS futexes or
//! WebAssembly `memory.atomic.wait` — so 128-bit `Live` values stay tear-free on every native and
//! `wasm32` target without pulling in `portable-atomic` or risking main-thread traps on web.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicU64, Ordering, fence};

pub(super) const KIND_MASK: u64 = 0b11;
pub(super) const KIND_SET: u64 = 0;
pub(super) const KIND_SNAP: u64 = 1;
pub(super) const KIND_PULSE: u64 = 2;
pub(super) const KIND_MOVING: u64 = 3;

/// Coherent point-in-time snapshot of a [`LiveSlot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Snapshot {
    /// Logical operation sequence packing `(generation << 2) | kind` (unchanged by `store_quiet`).
    pub(super) op_seq: u64,
    pub(super) value: u128,
    pub(super) active: u128,
    pub(super) hold_ns: u64,
}

impl Snapshot {
    #[inline]
    pub(super) const fn kind(self) -> u64 {
        self.op_seq & KIND_MASK
    }
}

/// Coherent 6-word seqlock storage for `Source`.
///
/// `seq` is even when stable and odd while a writer holds the critical section. Writers acquire an
/// odd `seq` via `compare_exchange_weak(..., Acquire, Relaxed)`, emit `fence(Release)` before any
/// payload store, update payload words with `Relaxed` stores, and publish `odd + 1` with `Release`
/// (or restore `odd - 1` with `Release` if zero payload words were written). Readers load an even
/// `s1 = seq.load(Acquire)`, read payload words with `Relaxed`, emit `fence(Acquire)`, and verify
/// `seq.load(Relaxed) == s1` (Boehm's C++11 atomic seqlock protocol).
pub(super) struct LiveSlot {
    seq: AtomicU64,
    value_lo: AtomicU64,
    value_hi: AtomicU64,
    active_lo: AtomicU64,
    active_hi: AtomicU64,
    hold_ns: AtomicU64,
    op_seq: AtomicU64,
}

impl LiveSlot {
    pub(super) const fn new(value: u128, initial_kind: u64) -> Self {
        Self {
            seq: AtomicU64::new(0),
            value_lo: AtomicU64::new(value as u64),
            value_hi: AtomicU64::new((value >> 64) as u64),
            active_lo: AtomicU64::new(0),
            active_hi: AtomicU64::new(0),
            hold_ns: AtomicU64::new(0),
            op_seq: AtomicU64::new(initial_kind & KIND_MASK),
        }
    }

    #[inline]
    fn acquire_write(&self) -> u64 {
        let mut cur = self.seq.load(Ordering::Relaxed);
        loop {
            if cur & 1 != 0 {
                std::hint::spin_loop();
                cur = self.seq.load(Ordering::Relaxed);
                continue;
            }
            let odd = cur.wrapping_add(1);
            match self
                .seq
                .compare_exchange_weak(cur, odd, Ordering::Acquire, Ordering::Relaxed)
            {
                Ok(_) => return odd,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    fn read_value_relaxed(&self) -> u128 {
        u128::from(self.value_lo.load(Ordering::Relaxed))
            | (u128::from(self.value_hi.load(Ordering::Relaxed)) << 64)
    }

    #[inline]
    fn write_value_relaxed(&self, bits: u128) {
        self.value_lo.store(bits as u64, Ordering::Relaxed);
        self.value_hi.store((bits >> 64) as u64, Ordering::Relaxed);
    }

    #[inline]
    fn write_active_relaxed(&self, bits: u128) {
        self.active_lo.store(bits as u64, Ordering::Relaxed);
        self.active_hi.store((bits >> 64) as u64, Ordering::Relaxed);
    }

    #[inline]
    fn next_op_seq(cur_op_seq: u64, kind: u64) -> u64 {
        (((cur_op_seq >> 2).wrapping_add(1)) << 2) | (kind & KIND_MASK)
    }

    /// Reads a coherent snapshot of `(op_seq, value, active, hold_ns)`.
    #[inline]
    pub(super) fn snapshot(&self) -> Snapshot {
        loop {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let value_lo = self.value_lo.load(Ordering::Relaxed);
            let value_hi = self.value_hi.load(Ordering::Relaxed);
            let active_lo = self.active_lo.load(Ordering::Relaxed);
            let active_hi = self.active_hi.load(Ordering::Relaxed);
            let hold_ns = self.hold_ns.load(Ordering::Relaxed);
            let op_seq = self.op_seq.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) == s1 {
                return Snapshot {
                    op_seq,
                    value: u128::from(value_lo) | (u128::from(value_hi) << 64),
                    active: u128::from(active_lo) | (u128::from(active_hi) << 64),
                    hold_ns,
                };
            }
        }
    }

    /// Reads a coherent `value` word pair.
    #[inline]
    pub(super) fn load_value(&self) -> u128 {
        loop {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let lo = self.value_lo.load(Ordering::Relaxed);
            let hi = self.value_hi.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) == s1 {
                return u128::from(lo) | (u128::from(hi) << 64);
            }
        }
    }

    /// Reads the current `op_seq & KIND_MASK` coherently.
    #[inline]
    pub(super) fn load_kind(&self) -> u64 {
        self.snapshot().kind()
    }

    /// Publishes `Live::set(bits)`. Returns `false` if `(value, kind)` is already unchanged.
    #[inline]
    pub(super) fn publish_set(&self, bits: u128) -> bool {
        let odd = self.acquire_write();
        let cur_op = self.op_seq.load(Ordering::Relaxed);
        let cur_kind = cur_op & KIND_MASK;
        let prev = self.read_value_relaxed();
        if (cur_kind == KIND_SET || cur_kind == KIND_SNAP) && prev == bits {
            self.seq.store(odd.wrapping_sub(1), Ordering::Release);
            return false;
        }
        fence(Ordering::Release);
        self.write_value_relaxed(bits);
        if cur_kind != KIND_SET {
            self.op_seq
                .store(Self::next_op_seq(cur_op, KIND_SET), Ordering::Relaxed);
        }
        self.seq.store(odd.wrapping_add(1), Ordering::Release);
        true
    }

    /// Publishes `Live::snap(bits)`. Returns `false` if already snapped to `bits`.
    #[inline]
    pub(super) fn publish_snap(&self, bits: u128) -> bool {
        let odd = self.acquire_write();
        let cur_op = self.op_seq.load(Ordering::Relaxed);
        let prev = self.read_value_relaxed();
        if (cur_op & KIND_MASK) == KIND_SNAP && prev == bits {
            self.seq.store(odd.wrapping_sub(1), Ordering::Release);
            return false;
        }
        fence(Ordering::Release);
        self.write_value_relaxed(bits);
        self.op_seq
            .store(Self::next_op_seq(cur_op, KIND_SNAP), Ordering::Relaxed);
        self.seq.store(odd.wrapping_add(1), Ordering::Release);
        true
    }

    /// Publishes `Live::set_with_velocity(bits, velocity)` atomically in one seqlock generation.
    #[inline]
    pub(super) fn publish_moving(&self, bits: u128, velocity: u128) {
        let odd = self.acquire_write();
        let cur_op = self.op_seq.load(Ordering::Relaxed);
        fence(Ordering::Release);
        self.write_value_relaxed(bits);
        self.write_active_relaxed(velocity);
        self.op_seq
            .store(Self::next_op_seq(cur_op, KIND_MOVING), Ordering::Relaxed);
        self.seq.store(odd.wrapping_add(1), Ordering::Release);
    }

    /// Publishes `Live::pulse(active, rest, hold_ns)` atomically in one seqlock generation.
    #[inline]
    pub(super) fn publish_pulse(&self, active_bits: u128, rest_bits: u128, hold_ns: u64) {
        let odd = self.acquire_write();
        let cur_op = self.op_seq.load(Ordering::Relaxed);
        fence(Ordering::Release);
        self.write_value_relaxed(rest_bits);
        self.write_active_relaxed(active_bits);
        self.hold_ns.store(hold_ns, Ordering::Relaxed);
        self.op_seq
            .store(Self::next_op_seq(cur_op, KIND_PULSE), Ordering::Relaxed);
        self.seq.store(odd.wrapping_add(1), Ordering::Release);
    }

    /// Stores `bits` into `value` without advancing `op_seq` (for `Live::store_quiet`).
    #[inline]
    pub(super) fn store_quiet(&self, bits: u128) {
        let odd = self.acquire_write();
        if self.read_value_relaxed() == bits {
            self.seq.store(odd.wrapping_sub(1), Ordering::Release);
            return;
        }
        fence(Ordering::Release);
        self.write_value_relaxed(bits);
        self.seq.store(odd.wrapping_add(1), Ordering::Release);
    }

    /// Advances `LiveText`'s revision counter and records `kind` atomically in one generation.
    #[inline]
    pub(super) fn bump_text_rev(&self, kind: u64) {
        let odd = self.acquire_write();
        let cur_op = self.op_seq.load(Ordering::Relaxed);
        let prev = self.read_value_relaxed();
        fence(Ordering::Release);
        self.write_value_relaxed(prev.wrapping_add(1));
        self.op_seq
            .store(Self::next_op_seq(cur_op, kind), Ordering::Relaxed);
        self.seq.store(odd.wrapping_add(1), Ordering::Release);
    }
}
