//! Host-side buffer trimming, re-entrancy-safe user-data access, and lower-bound Rust-heap
//! accounting for [`Session`].

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use super::{Session, UserDataTable};

const RC_HEADER: usize = 2 * std::mem::size_of::<usize>();

impl Session {
    /// Non-panicking variant of [`Session::with_user_data`] that returns `None` if the user-data
    /// map is already mutably borrowed on the call stack.
    pub(crate) fn try_with_user_data<T: Any + 'static, R>(
        &self,
        f: impl FnOnce(&T) -> R,
    ) -> Option<R> {
        let table = self.user_data_table()?;
        let map = table.try_borrow().ok()?;
        let item = map.get(&TypeId::of::<T>())?.downcast_ref::<T>()?;
        Some(f(item))
    }

    /// Non-panicking variant of [`Session::with_user_data_mut`] that returns `None` if the
    /// user-data map is already borrowed on the call stack.
    pub(crate) fn try_with_user_data_mut<T: Any + 'static, R>(
        &self,
        f: impl FnOnce(&mut T) -> R,
    ) -> Option<R> {
        let table = self.user_data_table()?;
        let mut map = table.try_borrow_mut().ok()?;
        let item = map.get_mut(&TypeId::of::<T>())?.downcast_mut::<T>()?;
        Some(f(item))
    }

    /// Drains queued dropped roots (invalidating cached `last_heap_bytes` when roots were
    /// released) and shrinks sparse per-session host user-data tables.
    pub(crate) fn trim_host_buffers(&mut self) {
        let had_roots = self.garbage.try_borrow().is_ok_and(|g| !g.is_empty());
        self.collect_pins();
        if had_roots {
            self.last_heap_bytes.set(0);
        }
        let Some(table) = self.user_data_table() else {
            return;
        };
        let Ok(mut map) = table.try_borrow_mut() else {
            return;
        };
        if map.is_empty() {
            if map.capacity() > 0 {
                map.shrink_to_fit();
            }
        } else {
            let cap = map.len().saturating_mul(2).max(4);
            if map.capacity() > cap {
                map.shrink_to(cap);
            }
        }
    }

    /// Lower-bound Rust-heap bytes owned by this session's Rune host wrappers (`garbage` root
    /// queue and `UserDataMap` including `Sched` tables), deduplicating shared `Rc` allocations
    /// via `seen_shared`. Does not include allocator metadata or opaque host user-data payloads.
    pub(crate) fn host_retained_bytes(&self, seen_shared: &mut HashSet<usize>) -> usize {
        let mut bytes = 0usize;
        if seen_shared.insert(Rc::as_ptr(&self.garbage) as usize) {
            bytes = bytes.saturating_add(
                RC_HEADER + std::mem::size_of::<RefCell<Vec<psychoscript::Root>>>(),
            );
            if let Ok(g) = self.garbage.try_borrow() {
                bytes = bytes.saturating_add(
                    g.capacity()
                        .saturating_mul(std::mem::size_of::<psychoscript::Root>()),
                );
            }
        }
        if let Some(table) = self.user_data_table()
            && seen_shared.insert(Rc::as_ptr(&table) as usize)
        {
            bytes = bytes.saturating_add(RC_HEADER + std::mem::size_of::<UserDataTable>());
            if let Ok(map) = table.try_borrow() {
                bytes = bytes.saturating_add(
                    map.capacity()
                        .saturating_mul(std::mem::size_of::<(TypeId, Box<dyn Any>)>() + 1),
                );
                if let Some(sched) = map
                    .get(&TypeId::of::<crate::task::Sched>())
                    .and_then(|b| b.downcast_ref::<crate::task::Sched>())
                {
                    bytes = bytes.saturating_add(sched.retained_bytes());
                }
            }
        }
        bytes
    }
}
