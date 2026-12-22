//! Decoded image storage: linear-premultiplied `Mip`, lazy `MipChain`, and `Decoded` container.

use std::sync::OnceLock;

use crate::{ColorGamut, IMAGE_CACHES_GAUGE, animated, blocks, mips, place};

/// Pixels are sRGB-encoded *linear-premultiplied* RGB plus linear alpha. Sampling with
/// `Rgba8UnormSrgb` yields linear-premultiplied RGBA, including between mip levels.
pub(crate) struct Mip {
    pub width: u32,
    pub height: u32,
    pub pixels: Box<[u8]>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Mip>() == 24);

/// Full-resolution linear-premultiplied mip 0 paired with optional eager straight-alpha mip 1
/// (for translucent images `<= 1024×1024`) and lazily materialized tail sub-mips in `sub`.
///
/// Opaque UI images `<= 1024×1024` drawn at 1:1 / Retina (`level == 0`) never allocate CPU
/// sub-mips (~33% pixel RAM saved); translucent images `<= 1024×1024` precompute bit-exact
/// straight-alpha mip 1 on the decode worker and defer mip 2+; huge images (`> 1024×1024`) build
/// the full pyramid eagerly off-thread so painting never stalls.
pub(crate) struct MipChain {
    mip0: Mip,
    mip1: Option<Mip>,
    _base_lease: procwatch::Lease,
    sub: OnceLock<(Box<[Mip]>, procwatch::Lease)>,
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
    web: Option<Box<crate::from_url::bitmap::WebBitmap>>,
    single_level: bool,
}

impl MipChain {
    pub(crate) fn empty() -> Self {
        Self {
            mip0: Mip { width: 0, height: 0, pixels: Box::new([]) },
            mip1: None,
            _base_lease: procwatch::Lease::empty(&IMAGE_CACHES_GAUGE),
            sub: OnceLock::new(),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
            web: None,
            single_level: true,
        }
    }

    pub(crate) fn from_mip0(mip0: Mip) -> Self {
        let lease = IMAGE_CACHES_GAUGE.track(mip0.pixels.len());
        Self {
            mip0,
            mip1: None,
            _base_lease: lease,
            sub: OnceLock::new(),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
            web: None,
            single_level: false,
        }
    }

    /// Mip level 0 only (`ImageLimits::with_mips(false)`): `len() == 1`, never generates sub-mips.
    pub(crate) fn from_mip0_only(mip0: Mip) -> Self {
        let lease = IMAGE_CACHES_GAUGE.track(mip0.pixels.len());
        Self {
            mip0,
            mip1: None,
            _base_lease: lease,
            sub: OnceLock::new(),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
            web: None,
            single_level: true,
        }
    }

    pub(crate) fn from_mip0_and_mip1(mip0: Mip, mip1: Mip) -> Self {
        let base_bytes = mip0.pixels.len().saturating_add(mip1.pixels.len());
        let lease = IMAGE_CACHES_GAUGE.track(base_bytes);
        Self {
            mip0,
            mip1: Some(mip1),
            _base_lease: lease,
            sub: OnceLock::new(),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
            web: None,
            single_level: false,
        }
    }

    #[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
    pub(crate) fn from_eager(mips: Vec<Mip>) -> Self {
        let mut iter = mips.into_iter();
        let mip0 = iter.next().expect("MipChain::from_eager requires at least mip 0");
        let lease = IMAGE_CACHES_GAUGE.track(mip0.pixels.len());
        let sub = OnceLock::new();
        if !iter.as_slice().is_empty() {
            let tail: Box<[Mip]> = iter.collect();
            let sub_bytes: usize = tail.iter().map(|m| m.pixels.len()).sum();
            let sub_lease = IMAGE_CACHES_GAUGE.track(sub_bytes);
            sub.set((tail, sub_lease)).ok();
        }
        Self {
            mip0,
            mip1: None,
            _base_lease: lease,
            sub,
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
            web: None,
            single_level: false,
        }
    }

    /// Lazy browser `ImageBitmap`-backed mip chain with zero upfront CPU pixel allocation.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
    pub(crate) fn from_web_bitmap(bitmap: crate::from_url::bitmap::WebBitmap) -> Self {
        let single_level = bitmap.is_single_level();
        Self {
            mip0: Mip { width: 0, height: 0, pixels: Box::new([]) },
            mip1: None,
            _base_lease: procwatch::Lease::empty(&IMAGE_CACHES_GAUGE),
            sub: OnceLock::new(),
            web: Some(Box::new(bitmap)),
            single_level,
        }
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
    #[inline]
    pub(crate) fn web_bitmap(&self) -> Option<&crate::from_url::bitmap::WebBitmap> {
        self.web.as_deref()
    }

    /// Base mip-0 dimensions without materializing lazy CPU pixels.
    #[inline]
    pub(crate) fn base_size(&self) -> Option<[u32; 2]> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
        if let Some(web) = &self.web {
            let [w, h] = web.size();
            return (w > 0 && h > 0).then_some([w, h]);
        }
        (self.mip0.width > 0 && self.mip0.height > 0).then_some([self.mip0.width, self.mip0.height])
    }

    /// Dimensions `(width, height)` of mip `level` without materializing CPU pixel buffers.
    #[inline]
    pub(crate) fn mip_dimensions(&self, level: usize) -> Option<(u32, u32)> {
        if level >= self.len() {
            return None;
        }
        let [w, h] = self.base_size()?;
        let (mw, mh) = mips::mip_dimensions(w, h, level);
        (mw > 0 && mh > 0).then_some((mw, mh))
    }

    #[inline]
    pub(crate) fn is_single_level(&self) -> bool {
        self.single_level
    }

    #[inline]
    pub(crate) fn first(&self) -> Option<&Mip> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
        if self.web.is_some() {
            return self.get(0);
        }
        (!self.is_empty()).then_some(&self.mip0)
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        let Some([w, h]) = self.base_size() else {
            return 0;
        };
        if self.single_level {
            return 1;
        }
        mips::mip_count_for(w, h)
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.base_size().is_none()
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    #[inline]
    pub(crate) fn has_sub_mips(&self) -> bool {
        self.sub.get().is_some()
    }

    /// CPU pixel bytes currently allocated by this mip chain (eager levels plus materialized tail).
    #[inline]
    pub(crate) fn materialized_bytes(&self) -> usize {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
        if let Some(web) = &self.web {
            return web.materialized_bytes();
        }
        let m1_bytes = self.mip1.as_ref().map_or(0, |m| m.pixels.len());
        let sub_bytes: usize = self
            .sub
            .get()
            .map_or(0, |(subs, _)| subs.iter().map(|m| m.pixels.len()).sum());
        self.mip0
            .pixels
            .len()
            .saturating_add(m1_bytes)
            .saturating_add(sub_bytes)
    }

    /// Borrows mip `level` zero-copy, lazily generating deferred sub-mips on first access.
    pub(crate) fn get(&self, level: usize) -> Option<&Mip> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
        if let Some(web) = &self.web {
            return web.get_mip(level);
        }
        if level == 0 {
            return Some(&self.mip0);
        }
        if level >= self.len() {
            return None;
        }
        if level == 1 && let Some(m1) = &self.mip1 {
            return Some(m1);
        }
        let (base, tail_start) = match &self.mip1 {
            Some(m1) => (m1, 2usize),
            None => (&self.mip0, 1usize),
        };
        let (subs, _) = self.sub.get_or_init(|| {
            let subs = mips::build_sub_mips(base);
            let sub_bytes: usize = subs.iter().map(|m| m.pixels.len()).sum();
            let lease = IMAGE_CACHES_GAUGE.track(sub_bytes);
            (subs, lease)
        });
        subs.get(level - tail_start)
    }

    #[cfg(test)]
    pub(crate) fn last(&self) -> Option<&Mip> {
        self.get(self.len().checked_sub(1)?)
    }

    #[inline]
    pub(crate) fn select_level(&self, drawn: [f32; 2]) -> Option<usize> {
        let [w, h] = self.base_size()?;
        if self.single_level {
            return Some(0);
        }
        mips::select_mip_level_for_size(w, h, drawn)
    }

    #[inline]
    pub(crate) fn pick_level(
        &self,
        drawn: [f32; 2],
        filter: place::ImageFilter,
        limit: u32,
    ) -> (usize, u32, u32) {
        let [w, h] = self.base_size().unwrap_or([0, 0]);
        if self.single_level {
            return (0, w, h);
        }
        mips::pick_mip_level_for_size(w, h, drawn, filter, limit)
    }
}

impl std::ops::Index<usize> for MipChain {
    type Output = Mip;

    #[inline]
    fn index(&self, index: usize) -> &Self::Output {
        self.get(index).expect("mip level out of bounds")
    }
}

pub(crate) struct Decoded {
    /// The image, or an animation's first frame (mip 0 eager, sub-mips lazy).
    pub mips: MipChain,
    /// Block-compressed mip chain (ASTC LDR or BC7) when loaded from KTX2 or `ImageCache::blocks`.
    pub blocks: Option<Box<blocks::BlockMipChain>>,
    /// An animation's other frames and timing.
    pub motion: Option<Box<animated::Motion>>,
    /// Intrinsic logical dimensions in CSS pixels when distinct from mip 0 (SVG documents).
    pub intrinsic: Option<[f32; 2]>,
    /// Colour gamut of the stored pixels (`Srgb`, `DisplayP3`, or `Bt2020`).
    pub gamut: ColorGamut,
    /// Verified true only when every decoded pixel across all mips has `alpha == 255`.
    pub opaque: bool,
}

impl Decoded {
    pub(crate) fn from_blocks(chain: blocks::BlockMipChain, gamut: ColorGamut) -> Self {
        Self {
            mips: MipChain::empty(),
            blocks: Some(Box::new(chain)),
            motion: None,
            intrinsic: None,
            gamut,
            opaque: false,
        }
    }

    #[inline]
    pub(crate) fn size(&self) -> Option<[u32; 2]> {
        if let Some(b) = self.blocks.as_deref() {
            Some(b.size)
        } else {
            self.mips.base_size()
        }
    }

    #[inline]
    pub(crate) fn is_non_empty(&self) -> bool {
        self.blocks.is_some() || !self.mips.is_empty()
    }

    #[inline]
    pub(crate) fn mip_count(&self) -> usize {
        self.blocks.as_deref().map_or_else(|| self.mips.len(), blocks::BlockMipChain::mip_count)
    }

    #[inline]
    pub(crate) fn select_level(&self, drawn: [f32; 2]) -> Option<usize> {
        self.blocks
            .as_deref()
            .map_or_else(|| self.mips.select_level(drawn), |b| b.select_level(drawn))
    }

    pub(crate) fn decoded_bytes(&self) -> usize {
        self.blocks
            .as_deref()
            .map_or(0, |b| b.total_bytes)
            .saturating_add(self.mips.materialized_bytes())
            .saturating_add(self.motion.as_deref().map_or(0, animated::Motion::decoded_bytes))
    }
}

#[cfg(test)]
#[path = "decoded_eager_tests.rs"]
mod eager_tests;
