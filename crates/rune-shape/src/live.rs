//! [`LiveShape`]: lock-guarded live [`Shape`] handle that wakes its subscribers through a shared
//! [`Source`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rune_core::live::Source;
use rune_core::sync::lock_unpoisoned;

use super::Shape;

struct LiveShapeState {
    current: Shape,
    spare: Shape,
    rev: u64,
}

struct LiveShapeInner {
    state: Mutex<LiveShapeState>,
    rev: AtomicU64,
}

fn stash_spare_shape(slot: &mut Shape, mut recycled: Shape) {
    recycled.clear();
    if recycled.retained_bytes() >= slot.retained_bytes() {
        *slot = recycled;
    }
}

/// Latest-wins vector [`Shape`] handle backed by an active wake source.
///
/// Bind with `canvas_live` or `El::live_shape` to update geometry from `Tx::live_only` handlers
/// or background threads without rebuilding or laying out the view. Equal shapes do not wake
/// subscribers. Use [`Self::update`] to rebuild geometry in a cleared, capacity-recycled [`Shape`]
/// buffer without holding the internal lock while the closure runs.
#[derive(Clone)]
pub struct LiveShape {
    inner: Arc<LiveShapeInner>,
    #[doc(hidden)]
    pub source: Arc<Source>,
}

impl Default for LiveShape {
    fn default() -> Self {
        Self::new(Shape::new())
    }
}

impl std::fmt::Debug for LiveShape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveShape").finish_non_exhaustive()
    }
}

impl LiveShape {
    /// Creates a new live shape holding `shape`.
    pub fn new(shape: Shape) -> Self {
        Self {
            inner: Arc::new(LiveShapeInner {
                state: Mutex::new(LiveShapeState {
                    current: shape,
                    spare: Shape::new(),
                    rev: 0,
                }),
                rev: AtomicU64::new(0),
            }),
            source: Source::new(0),
        }
    }

    /// Returns a clone of the current [`Shape`].
    pub fn get(&self) -> Shape {
        lock_unpoisoned(&self.inner.state).current.clone()
    }

    /// Approximate heap bytes owned by this live shape handle (current and recycled spare buffers).
    #[doc(hidden)]
    pub fn retained_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<LiveShapeInner>();
        if let Ok(st) = self.inner.state.try_lock() {
            bytes = bytes
                .saturating_add(st.current.retained_bytes())
                .saturating_add(st.spare.retained_bytes());
        }
        bytes
    }

    /// Replaces the stored [`Shape`]. Returns `false` without waking subscribers when `shape`
    /// equals the current one.
    pub fn set(&self, shape: Shape) -> bool {
        {
            let mut inner = lock_unpoisoned(&self.inner.state);
            if inner.current == shape {
                stash_spare_shape(&mut inner.spare, shape);
                return false;
            }
            let prev = std::mem::replace(&mut inner.current, shape);
            stash_spare_shape(&mut inner.spare, prev);
            inner.rev = inner.rev.wrapping_add(1);
            self.inner.rev.store(inner.rev, Ordering::Release);
        }
        self.source.notify();
        true
    }

    /// Rebuilds the stored [`Shape`] from a cleared, capacity-recycled buffer without holding the
    /// internal lock while `f` runs. Returns `false` without waking subscribers when the returned
    /// shape equals the current one.
    pub fn update(&self, f: impl FnOnce(Shape) -> Shape) -> bool {
        let mut buf = {
            let mut inner = lock_unpoisoned(&self.inner.state);
            std::mem::take(&mut inner.spare)
        };
        buf.clear();
        let next = f(buf);
        self.set(next)
    }

    #[doc(hidden)]
    #[inline]
    pub fn rev(&self) -> u64 {
        self.inner.rev.load(Ordering::Acquire)
    }

    #[doc(hidden)]
    pub fn read_into(&self, dst: &mut Shape) -> u64 {
        let inner = lock_unpoisoned(&self.inner.state);
        dst.ops.clone_from(&inner.current.ops);
        dst.gradients.clone_from(&inner.current.gradients);
        dst.view_box = inner.current.view_box;
        inner.rev
    }
}
