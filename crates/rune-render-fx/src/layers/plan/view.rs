//! Pool views and source descriptors for `layers::plan`.

use super::Held;

/// Where a target the plan has placed is before the frame's moves: in a layer's slot, at a place
/// in a pool, or not yet made. The plan reads its [`Held`] there, in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Slot(usize),
    Retained(usize),
    Spare(usize),
    New([u32; 2]),
    NewMipped([u32; 2]),
}

/// A target that can say what it is to the plan, without a device.
pub trait Describe {
    fn held(&self) -> Held;
}

/// The target pools as the frame starts. The plan reads them where they are and moves nothing.
pub struct Pools<'a, T> {
    pub slots: &'a [Option<T>],
    pub retained: &'a [T],
    pub spare: &'a [T],
    pub bpp: u64,
}

impl<T: Describe> Pools<'_, T> {
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub(super) fn held(&self, source: Source) -> Held {
        match source {
            Source::Slot(index) => self.slots[index]
                .as_ref()
                .expect("the plan places only targets that exist")
                .held(),
            Source::Retained(at) => self.retained[at].held(),
            Source::Spare(at) => self.spare[at].held(),
            Source::New(size) => Held::new(size, self.bpp),
            Source::NewMipped(size) => Held::new_mipped(size, self.bpp),
        }
    }
}

/// Which backing pool an unmoved [`View`] indexes directly (1 B instead of an 8 B `fn` pointer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ViewOrigin {
    Retained,
    Spare,
}

impl ViewOrigin {
    #[inline]
    const fn source(self, place: usize) -> Source {
        match self {
            Self::Retained => Source::Retained(place),
            Self::Spare => Source::Spare(place),
        }
    }
}

/// A pool as the plan has rearranged it so far. Until the plan first moves a target in or out, it
/// is the pool itself, read in place; from then on `order` says where each place's target is.
#[derive(Clone)]
pub struct View {
    pub(super) order: Vec<Source>,
    pub(super) len: u32,
    origin: ViewOrigin,
    /// Test-only: every place the plan has read or copied, over every frame.
    #[cfg(any(test, feature = "test-hooks"))]
    pub visits: u64,
}

#[cfg(all(target_pointer_width = "64", not(any(test, feature = "test-hooks"))))]
const _: () = {
    assert!(std::mem::size_of::<View>() <= 32);
};

#[cfg(all(target_pointer_width = "64", any(test, feature = "test-hooks")))]
const _: () = {
    assert!(std::mem::size_of::<View>() <= 40);
};

impl View {
    pub(super) fn new(origin: ViewOrigin) -> Self {
        Self {
            order: Vec::new(),
            len: 0,
            origin,
            #[cfg(any(test, feature = "test-hooks"))]
            visits: 0,
        }
    }

    /// Starts a frame on a pool of `len` targets.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub(super) fn reset(&mut self, len: usize) {
        self.len = u32::try_from(len).expect("layer pool length fits in u32");
        self.order.clear();
    }

    /// The target at `place`.
    pub(super) fn held<T: Describe>(&mut self, place: usize, pools: &Pools<'_, T>) -> Held {
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.visits += 1;
        }
        pools.held(self.source(place))
    }

    /// Where the target at `place` is before the frame's moves.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub(super) fn source(&self, place: usize) -> Source {
        if !self.order.is_empty() {
            self.order[place]
        } else {
            self.origin.source(place)
        }
    }

    /// The first place whose target passes `test`.
    pub(super) fn position<T: Describe>(
        &mut self,
        pools: &Pools<'_, T>,
        test: impl Fn(&Held) -> bool,
    ) -> Option<usize> {
        (0..self.len as usize).find(|&place| test(&self.held(place, pools)))
    }

    /// What every target in it costs.
    pub(super) fn bytes<T: Describe>(&mut self, pools: &Pools<'_, T>) -> u64 {
        (0..self.len as usize)
            .map(|place| self.held(place, pools).bytes)
            .fold(0u64, u64::saturating_add)
    }

    /// The place of the least recently used target, the first of equals.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub(super) fn oldest<T: Describe>(&mut self, pools: &Pools<'_, T>) -> usize {
        (0..self.len as usize)
            .min_by_key(|&place| self.held(place, pools).last_used)
            .unwrap()
    }

    /// Takes the target at `place` out, the last one taking its place, as `Vec::swap_remove` does.
    pub(super) fn swap_remove(&mut self, place: usize) -> Source {
        self.own_order();
        self.len -= 1;
        self.order.swap_remove(place)
    }

    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn push(&mut self, source: Source) {
        self.own_order();
        self.len = self
            .len
            .checked_add(1)
            .expect("layer pool length fits in u32");
        self.order.push(source);
    }

    /// From the first move on, the plan keeps the pool's order itself.
    fn own_order(&mut self) {
        if !self.order.is_empty() || self.len == 0 {
            return;
        }
        let len = self.len as usize;
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.visits += u64::from(self.len);
        }
        let origin = self.origin;
        self.order
            .extend((0..len).map(|place| origin.source(place)));
    }
}
