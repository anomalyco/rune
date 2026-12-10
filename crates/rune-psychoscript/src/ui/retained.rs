//! Accurate Rust-heap accounting for cached frozen [`Templates`] and [`HostTemplates`].

use std::collections::HashSet;
use std::rc::Rc;

use crate::Data;
use crate::handle::PinGuard;

use super::RecordedColor;
use super::host::{CachedEntry, HostTemplate, HostTemplates, Prop};
use super::templates::{Template, Templates};

const RC_HEADER: usize = 2 * std::mem::size_of::<usize>();

/// Iterative owned Rust-heap byte estimate beneath `root` (excluding `size_of::<Data>()`).
fn data_retained_bytes(root: &Data) -> usize {
    let mut total = 0usize;
    let mut stack = vec![root];
    while let Some(item) = stack.pop() {
        match item {
            Data::Nil | Data::Bool(_) | Data::Integer(_) | Data::Number(_) => {}
            Data::String(s) => total = total.saturating_add(s.capacity()),
            Data::Bytes(b) => total = total.saturating_add(b.capacity()),
            Data::List(items) => {
                total = total
                    .saturating_add(items.capacity().saturating_mul(std::mem::size_of::<Data>()));
                stack.extend(items.iter());
            }
            Data::Map(map) => {
                for (k, v) in map {
                    total = total
                        .saturating_add(k.capacity())
                        .saturating_add(std::mem::size_of::<(String, Data)>());
                    stack.push(v);
                }
            }
        }
    }
    total
}

fn prop_retained_bytes(prop: &Option<Prop>) -> usize {
    match prop {
        Some(Prop::String(s)) => s.capacity(),
        Some(Prop::Data(d)) => data_retained_bytes(d),
        Some(Prop::Bool(_) | Prop::Number(_) | Prop::Function(_)) | None => 0,
    }
}

impl HostTemplates {
    /// Shrinks sparse host-template backing capacity with 2× hysteresis (and to 0 when empty).
    pub(crate) fn trim(&mut self) {
        if self.entries.is_empty() {
            if self.entries.capacity() > 0 {
                self.entries.shrink_to_fit();
            }
            return;
        }
        let cap = self.entries.len().saturating_mul(2).max(16);
        if self.entries.capacity() > cap {
            self.entries.shrink_to(cap);
        }
    }

    /// Approximate Rust-heap bytes owned by cached frozen host-node templates, deduplicating
    /// shared `Rc` allocations via `seen_shared`.
    pub(crate) fn retained_bytes(&self, seen_shared: &mut HashSet<usize>) -> usize {
        let mut bytes = self
            .entries
            .capacity()
            .saturating_mul(std::mem::size_of::<(u64, HostTemplate)>() + 1);
        for t in self.entries.values() {
            if seen_shared.insert(Rc::as_ptr(&t.entries).cast::<()>().addr()) {
                bytes = bytes.saturating_add(
                    RC_HEADER.saturating_add(
                        t.entries
                            .len()
                            .saturating_mul(std::mem::size_of::<CachedEntry>()),
                    ),
                );
                for entry in t.entries.iter() {
                    bytes = bytes
                        .saturating_add(entry.name.heap_bytes())
                        .saturating_add(prop_retained_bytes(&entry.prop));
                }
            }
            if seen_shared.insert(Rc::as_ptr(&t._pinned).addr()) {
                bytes = bytes
                    .saturating_add(RC_HEADER.saturating_add(std::mem::size_of::<PinGuard>()));
            }
        }
        bytes
    }
}

impl Templates {
    /// Approximate Rust-heap bytes owned by cached frozen `El` templates and custom host
    /// templates, deduplicating shared `Rc` allocations via `seen_shared`.
    pub(crate) fn retained_bytes(&self, seen_shared: &mut HashSet<usize>) -> usize {
        let mut bytes = self
            .nodes
            .capacity()
            .saturating_mul(std::mem::size_of::<((u64, u8), Template)>() + 1);
        for t in self.nodes.values() {
            bytes = bytes
                .saturating_add(t.body.retained_bytes())
                .saturating_add(
                    t.colors
                        .len()
                        .saturating_mul(std::mem::size_of::<(Box<str>, RecordedColor)>()),
                )
                .saturating_add(t.colors.iter().map(|(n, _)| n.len()).sum::<usize>());
            if seen_shared.insert(Rc::as_ptr(&t._pinned).addr()) {
                bytes = bytes
                    .saturating_add(RC_HEADER.saturating_add(std::mem::size_of::<PinGuard>()));
            }
        }
        bytes.saturating_add(self.host.retained_bytes(seen_shared))
    }
}
