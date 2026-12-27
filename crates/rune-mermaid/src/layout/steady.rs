//! Layouts that only grow while a diagram streams in. A build of a source still arriving holds
//! to the layout of the same source one line shorter: no node moves back a rank or changes
//! places with a node it was laid out beside, nodes only move on along their ranks (right in a
//! top-down diagram, down in a left-right one), never back toward where they were, and no gap
//! between ranks narrows. A new edge that would pull a node a rank further and leave the
//! diagram shorter for one line, only for the next line to stretch it again, leaves it as tall
//! as it was instead. The finished source lays out afresh, as a diagram that never streamed
//! does, and settles there in one glide.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

#[cfg(target_os = "android")]
use rune_core::tls::thread_local;

pub(crate) use crate::steady_mem::{SteadyMemo as Memo, SteadyMemory as Memory};

/// Trailing `ids` tag prefix marking a keyed subgraph memo without changing the `MD01` wire
/// format (Mermaid identifiers cannot contain NUL).
const KEY_PREFIX: char = '\0';
/// Cap on keyed memos stored in one build, leaving room for unkeyed root layouts under the wire
/// protocol's 256-layout ceiling.
const MAX_KEYED_LAYOUTS: usize = 250;

fn memo_key(m: &Memo) -> Option<&str> {
    m.ids.last().and_then(|s| s.strip_prefix(KEY_PREFIX))
}

fn memo_ids(m: &Memo) -> &[String] {
    if memo_key(m).is_some() {
        &m.ids[..m.ids.len() - 1]
    } else {
        &m.ids
    }
}

impl Memo {
    /// This memo for a layout of nodes named `ids`, each where the node of its name was. The
    /// placer it goes to only reads ranks and places, so it leaves `ids` empty rather than
    /// cloning every name ([`layout`] stores the new layout's own names in the memo it keeps).
    fn renamed(&self, ids: &[String]) -> Memo {
        let prev_ids = memo_ids(self);
        if ids.is_empty() || prev_ids.is_empty() {
            return Memo {
                rank: self.rank.clone(),
                along: self.along.clone(),
                depth: self.depth.clone(),
                ids: Vec::new(),
            };
        }
        let was: HashMap<&str, usize> = prev_ids
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i))
            .collect();
        let (mut rank, mut along) = (Vec::with_capacity(ids.len()), Vec::with_capacity(ids.len()));
        for id in ids {
            let o = was.get(id.as_str()).copied();
            rank.push(o.and_then(|o| self.rank.get(o).copied()).unwrap_or(0));
            along.push(o.and_then(|o| self.along.get(o).copied().flatten()));
        }
        Memo {
            rank,
            along,
            depth: self.depth.clone(),
            ids: Vec::new(),
        }
    }
}

struct Build {
    prev: Option<Rc<Memory>>,
    next: Memory,
}

thread_local! {
    // Scoped synchronous layout-build scratch restored on `Drop` by `build`; never persists across builds.
    static BUILD: RefCell<Option<Build>> = const { RefCell::new(None) };
}

/// Runs `f`, a scene build, holding its layouts to `prev`'s, and returns what they laid out.
#[cfg_attr(not(feature = "ui"), allow(dead_code))]
pub(crate) fn build<R>(prev: Option<Rc<Memory>>, f: impl FnOnce() -> R) -> (R, Memory) {
    struct Restore(Option<Build>);
    impl Drop for Restore {
        fn drop(&mut self) {
            BUILD.set(self.0.take());
        }
    }
    let restore = Restore(BUILD.replace(Some(Build {
        prev,
        next: Memory::default(),
    })));
    let out = f();
    let next = BUILD
        .with_borrow_mut(|b| b.take().map(|b| b.next))
        .unwrap_or_default();
    drop(restore);
    (out, next)
}

/// Runs one layout of nodes named `ids`: `place` gets the memo this layout's counterpart in the
/// last build left (`None` outside a streaming build, or for a first one) and returns what it
/// placed and the memo for the next build.
pub(crate) fn layout<T>(
    ids: &[String],
    place: impl FnOnce(Option<&Memo>) -> Option<(T, Memo)>,
) -> Option<T> {
    layout_inner(None, ids, place)
}

/// Like [`layout`], matched against the previous build by `key` instead of call order so
/// independently laid-out subgraphs keep their own memos as groups appear or disappear.
pub(crate) fn layout_keyed<T>(
    key: &str,
    ids: &[String],
    place: impl FnOnce(Option<&Memo>) -> Option<(T, Memo)>,
) -> Option<T> {
    layout_inner(Some(key), ids, place)
}

fn layout_inner<T>(
    key: Option<&str>,
    ids: &[String],
    place: impl FnOnce(Option<&Memo>) -> Option<(T, Memo)>,
) -> Option<T> {
    let Some((prev, at)) = BUILD.with_borrow(|b| {
        b.as_ref().map(|b| {
            let unkeyed = if key.is_none() {
                b.next.layouts.iter().filter(|m| memo_key(m).is_none()).count()
            } else {
                0
            };
            (b.prev.clone(), unkeyed)
        })
    }) else {
        return place(None).map(|p| p.0);
    };
    let held = prev
        .as_ref()
        .and_then(|m| match key {
            Some(k) => m.layouts.iter().find(|entry| memo_key(entry) == Some(k)),
            None => m.layouts.iter().filter(|entry| memo_key(entry).is_none()).nth(at),
        })
        .map(|m| m.renamed(ids));
    let placed = place(held.as_ref());
    let (out, mut memo) = placed.map_or((None, Memo::default()), |(t, m)| (Some(t), m));
    memo.ids = ids.to_vec();
    if let Some(k) = key {
        let mut tag = String::with_capacity(1 + k.len());
        tag.push(KEY_PREFIX);
        tag.push_str(k);
        memo.ids.push(tag);
    }
    BUILD.with_borrow_mut(|b| {
        if let Some(b) = b {
            if let Some(k) = key {
                if let Some(slot) = b.next.layouts.iter_mut().find(|entry| memo_key(entry) == Some(k)) {
                    *slot = memo;
                } else if b.next.layouts.len() < MAX_KEYED_LAYOUTS {
                    b.next.layouts.push(memo);
                }
            } else {
                b.next.layouts.push(memo);
            }
        }
    });
    out
}

/// Whether the last build turned a horizontal diagram upright, so this one stays turned.
pub(crate) fn turned() -> bool {
    BUILD.with_borrow(|b| {
        b.as_ref()
            .and_then(|b| b.prev.as_ref())
            .is_some_and(|m| m.turned)
    })
}

pub(crate) fn set_turned(turned: bool) {
    BUILD.with_borrow_mut(|b| {
        if let Some(b) = b {
            b.next.turned = turned;
        }
    });
}

/// The top left corner a drawing with bounds `b` is drawn from: never further in than the last
/// build's, so a diagram growing up or left moves its nodes on, and one drawing less far out
/// than before doesn't move them back. A turned diagram starts afresh.
pub(crate) fn origin(b: [f32; 4], turned: bool) -> [f32; 2] {
    BUILD.with_borrow_mut(|build| {
        let Some(build) = build else {
            return [b[0], b[1]];
        };
        let was = build
            .prev
            .as_ref()
            .filter(|m| m.turned == turned)
            .and_then(|m| m.origin);
        let o = was.map_or([b[0], b[1]], |o| [o[0].min(b[0]), o[1].min(b[1])]);
        build.next.origin = Some(o);
        o
    })
}

#[cfg(all(test, feature = "ui"))]
#[path = "steady_tests.rs"]
mod tests;
