//! Zero-allocation snapshots of the active thread-local memo scope for [`super::panic_boundary`]
//! unwind rollback.

use std::rc::Rc;

use crate::KeyboardShift;
use crate::memo::provided::IdNode;
use crate::memo::reads::{Read, recycle_reads};
use crate::memo::{Reads, Replayed, SCOPES};
use crate::runtime::cx::WindowSizeRead;

struct ReadsCheckpoint {
    cx_len: usize,
    states_len: usize,
    deps_len: usize,
    deferred_len: usize,
    /// `note_reads` overwrites an existing `Read::KeyboardShift` slot in place instead of
    /// appending; record its index and prior policy so unwind restores it without cloning.
    keyboard_shift: Option<(usize, KeyboardShift)>,
}

impl ReadsCheckpoint {
    #[inline]
    fn capture(reads: &Reads) -> Self {
        let Reads { cx, states, deps, deferred } = reads;
        let keyboard_shift = cx.iter().enumerate().find_map(|(i, r)| match r {
            Read::KeyboardShift(policy) => Some((i, *policy)),
            _ => None,
        });
        Self {
            cx_len: cx.len(),
            states_len: states.len(),
            deps_len: deps.len(),
            deferred_len: deferred.len(),
            keyboard_shift,
        }
    }

    fn rewind(self, reads: &mut Reads) {
        let Reads { cx, states, deps, deferred } = reads;
        cx.truncate(self.cx_len);
        states.truncate(self.states_len);
        deps.truncate(self.deps_len);
        deferred.truncate(self.deferred_len);
        if let Some((idx, policy)) = self.keyboard_shift
            && let Some(slot) = cx.get_mut(idx)
        {
            *slot = Read::KeyboardShift(policy);
        }
    }
}

struct ReplayedCheckpoint {
    caret: bool,
    window_size: WindowSizeRead,
    window_focused: bool,
    a11y_active: bool,
    system_screen_reader: bool,
    edr_headroom: bool,
    shader_statuses_len: usize,
    network_status: bool,
    input_source: bool,
    shortcuts_inhibit_status: bool,
    blur_allowed: bool,
    clock_generation: bool,
    keyboard_inset: bool,
    wall_wake: Option<i128>,
    keyboard_shift: Option<KeyboardShift>,
    retained_seen: bool,
    layout_len: usize,
}

impl ReplayedCheckpoint {
    #[inline]
    fn capture(replayed: &Replayed) -> Self {
        let Replayed {
            caret,
            window_size,
            window_focused,
            a11y_active,
            system_screen_reader,
            edr_headroom,
            shader_statuses,
            network_status,
            input_source,
            shortcuts_inhibit_status,
            blur_allowed,
            clock_generation,
            keyboard_inset,
            wall_wake,
            keyboard_shift,
            retained_seen,
            layout,
        } = replayed;
        Self {
            caret: *caret,
            window_size: *window_size,
            window_focused: *window_focused,
            a11y_active: *a11y_active,
            system_screen_reader: *system_screen_reader,
            edr_headroom: *edr_headroom,
            shader_statuses_len: shader_statuses.len(),
            network_status: *network_status,
            input_source: *input_source,
            shortcuts_inhibit_status: *shortcuts_inhibit_status,
            blur_allowed: *blur_allowed,
            clock_generation: *clock_generation,
            keyboard_inset: *keyboard_inset,
            wall_wake: *wall_wake,
            keyboard_shift: *keyboard_shift,
            retained_seen: *retained_seen,
            layout_len: layout.len(),
        }
    }

    fn rewind(self, replayed: &mut Replayed) {
        let Replayed {
            caret,
            window_size,
            window_focused,
            a11y_active,
            system_screen_reader,
            edr_headroom,
            shader_statuses,
            network_status,
            input_source,
            shortcuts_inhibit_status,
            blur_allowed,
            clock_generation,
            keyboard_inset,
            wall_wake,
            keyboard_shift,
            retained_seen,
            layout,
        } = replayed;
        *caret = self.caret;
        *window_size = self.window_size;
        *window_focused = self.window_focused;
        *a11y_active = self.a11y_active;
        *system_screen_reader = self.system_screen_reader;
        *edr_headroom = self.edr_headroom;
        shader_statuses.truncate(self.shader_statuses_len);
        *network_status = self.network_status;
        *input_source = self.input_source;
        *shortcuts_inhibit_status = self.shortcuts_inhibit_status;
        *blur_allowed = self.blur_allowed;
        *clock_generation = self.clock_generation;
        *keyboard_inset = self.keyboard_inset;
        *wall_wake = self.wall_wake;
        *keyboard_shift = self.keyboard_shift;
        *retained_seen = self.retained_seen;
        layout.truncate(self.layout_len);
    }
}

struct InnerMemoCheckpoint {
    path_len: usize,
    nested_len: usize,
    reads_len: usize,
    parent_nested_len: usize,
    parent_reads: Option<ReadsCheckpoint>,
    retained_region: u64,
    verifying: bool,
    env: u64,
    provided: Option<Rc<IdNode>>,
    replayed: ReplayedCheckpoint,
}

pub(super) struct MemoCheckpoint {
    scopes_len: usize,
    inner: Option<InnerMemoCheckpoint>,
}

impl MemoCheckpoint {
    #[inline]
    pub(super) fn capture() -> Self {
        SCOPES.with_borrow(|scopes| {
            let inner = scopes.last().map(|s| InnerMemoCheckpoint {
                path_len: s.path.len(),
                nested_len: s.nested.len(),
                reads_len: s.reads.len(),
                parent_nested_len: s.nested.last().map_or(0, Vec::len),
                parent_reads: s.reads.last().map(ReadsCheckpoint::capture),
                retained_region: s.retained_region,
                verifying: s.verifying,
                env: s.env,
                provided: s.provided.clone(),
                replayed: ReplayedCheckpoint::capture(&s.replayed),
            });
            Self {
                scopes_len: scopes.len(),
                inner,
            }
        })
    }

    #[inline]
    pub(super) fn is_verifying(&self) -> bool {
        self.inner.as_ref().is_some_and(|i| i.verifying)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn rewind(self) {
        SCOPES
            .try_with(|scopes| {
                let Ok(mut scopes) = scopes.try_borrow_mut() else {
                    return;
                };
                scopes.truncate(self.scopes_len);
                let (Some(inner), Some(s)) = (self.inner, scopes.last_mut()) else {
                    return;
                };
                s.path.truncate(inner.path_len);
                s.nested.truncate(inner.nested_len);
                if let Some(parent) = s.nested.last_mut() {
                    parent.truncate(inner.parent_nested_len);
                }
                while s.reads.len() > inner.reads_len {
                    if let Some(reads) = s.reads.pop() {
                        recycle_reads(reads);
                    }
                }
                if let (Some(cp), Some(parent_reads)) = (inner.parent_reads, s.reads.last_mut()) {
                    cp.rewind(parent_reads);
                }
                s.retained_region = inner.retained_region;
                s.verifying = inner.verifying;
                s.env = inner.env;
                s.provided = inner.provided;
                // `measure_view` and retained-region commit/expand reconcile
                // `cx.defaults.keyboard_shift` from `replayed.keyboard_shift`, so rewinding it here
                // also discards any `Cx::keyboard_shift` write made before the panic.
                inner.replayed.rewind(&mut s.replayed);
            })
            .ok();
    }
}
