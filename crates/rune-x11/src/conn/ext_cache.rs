//! Lock-free extension cache for the nine known X11 extensions, with a `Mutex` overflow list and
//! a seqlock so batched `prefetch_extensions` updates are observed atomically by `snapshot`.

#![forbid(unsafe_code)]

use core::hint::spin_loop;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use std::sync::Mutex;

use super::{ExtensionInformation, ExtensionSet};

pub(super) const KNOWN_EXT_COUNT: usize = 9;
pub(super) const EXT_UNQUERIED: u32 = 0;
pub(super) const EXT_ABSENT: u32 = 1;
pub(super) const EXT_PRESENT_TAG: u32 = 2;

#[inline]
pub(super) const fn ext_slot_index(name: &str) -> Option<usize> {
    match name.as_bytes() {
        b"RANDR" => Some(0),
        b"XInputExtension" => Some(1),
        b"XFIXES" => Some(2),
        b"SYNC" => Some(3),
        b"SHAPE" => Some(4),
        b"MIT-SHM" => Some(5),
        b"RENDER" => Some(6),
        b"XKEYBOARD" => Some(7),
        b"DRI3" => Some(8),
        _ => None,
    }
}

#[inline]
pub(super) const fn pack_ext(info: Option<ExtensionInformation>) -> u32 {
    match info {
        None => EXT_ABSENT,
        Some(i) => {
            EXT_PRESENT_TAG
                | ((i.major_opcode as u32) << 8)
                | ((i.first_event as u32) << 16)
                | ((i.first_error as u32) << 24)
        }
    }
}

#[inline]
pub(super) const fn unpack_ext(raw: u32) -> Option<Option<ExtensionInformation>> {
    match raw {
        EXT_UNQUERIED => None,
        EXT_ABSENT => Some(None),
        v => Some(Some(ExtensionInformation {
            major_opcode: (v >> 8) as u8,
            first_event: (v >> 16) as u8,
            first_error: (v >> 24) as u8,
        })),
    }
}

/// Restores `batch_seq` to its next even value on drop so a panic (e.g. overflow-`Vec` OOM)
/// while holding the batch-write lock can never leave `snapshot` readers spinning forever.
struct SeqWriteGuard<'a> {
    seq: &'a AtomicU64,
    next: u64,
}

impl Drop for SeqWriteGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.seq.store(self.next, Ordering::Release);
    }
}

fn insert_other(
    other: &mut Vec<(&'static str, Option<ExtensionInformation>)>,
    name: &'static str,
    info: Option<ExtensionInformation>,
) {
    if let Some((_, slot)) = other.iter_mut().find(|(n, _)| *n == name) {
        *slot = info;
    } else {
        other.push((name, info));
    }
}

pub(super) struct ExtensionCache {
    /// Even when idle; odd while a batch writer holding `other` updates `known`.
    batch_seq: AtomicU64,
    known: [AtomicU32; KNOWN_EXT_COUNT],
    other: Mutex<Vec<(&'static str, Option<ExtensionInformation>)>>,
}

impl Default for ExtensionCache {
    fn default() -> Self {
        Self {
            batch_seq: AtomicU64::new(0),
            known: [const { AtomicU32::new(EXT_UNQUERIED) }; KNOWN_EXT_COUNT],
            other: Mutex::new(Vec::new()),
        }
    }
}

impl ExtensionCache {
    #[inline]
    pub(super) fn get(&self, name: &str) -> Option<Option<ExtensionInformation>> {
        if let Some(idx) = ext_slot_index(name) {
            return unpack_ext(self.known[idx].load(Ordering::Acquire));
        }
        let other = self.other.lock().unwrap_or_else(|e| e.into_inner());
        other.iter().find(|&&(n, _)| n == name).map(|&(_, v)| v)
    }

    pub(super) fn insert(&self, name: &'static str, info: Option<ExtensionInformation>) {
        if let Some(idx) = ext_slot_index(name) {
            self.known[idx].store(pack_ext(info), Ordering::Release);
            return;
        }
        let mut other = self.other.lock().unwrap_or_else(|e| e.into_inner());
        insert_other(&mut other, name, info);
    }

    /// Publishes a batch of resolved extensions under `other`'s mutex and the seqlock so
    /// concurrent `snapshot` readers observe either none or all of the batch's known entries.
    pub(super) fn insert_batch(&self, entries: &[(&'static str, Option<ExtensionInformation>)]) {
        if entries.is_empty() {
            return;
        }
        let mut other = self.other.lock().unwrap_or_else(|e| e.into_inner());
        let seq = self.batch_seq.load(Ordering::Relaxed);
        self.batch_seq.store(seq.wrapping_add(1), Ordering::Release);
        // Prevent subsequent slot stores from reordering before the odd `batch_seq` store.
        fence(Ordering::Release);
        let guard = SeqWriteGuard { seq: &self.batch_seq, next: seq.wrapping_add(2) };
        for &(name, info) in entries {
            if let Some(idx) = ext_slot_index(name) {
                self.known[idx].store(pack_ext(info), Ordering::Release);
            } else {
                insert_other(&mut other, name, info);
            }
        }
        drop(guard);
    }

    #[inline]
    pub(super) fn snapshot(&self) -> ExtensionSet {
        loop {
            let s1 = self.batch_seq.load(Ordering::Acquire);
            if s1 & 1 != 0 {
                spin_loop();
                continue;
            }
            let slot = |idx: usize| unpack_ext(self.known[idx].load(Ordering::Relaxed)).flatten();
            let snap = ExtensionSet {
                randr: slot(0),
                xinput: slot(1),
                xfixes: slot(2),
                sync: slot(3),
                shape: slot(4),
                shm: slot(5),
                render: slot(6),
                xkb: slot(7),
                dri3: slot(8),
            };
            // Pairs with the writer's `fence(Ordering::Release)` before verifying `batch_seq`.
            fence(Ordering::Acquire);
            if self.batch_seq.load(Ordering::Relaxed) == s1 {
                return snap;
            }
        }
    }
}
