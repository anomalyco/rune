//! The effect pipelines: one per effect family, blend and target format, each built the first
//! time a frame draws it. On a cold Metal shader cache a pipeline costs 20 to 150 ms of GPU code
//! generation, a blend state or a format as much as a family, so a renderer that only ever glows
//! builds one pipeline, not all sixteen of every format. Those a frame needs at once build in
//! parallel. The mask pyramid's and the backdrop blur's passes (`Passes`) wait for first use too.

use std::sync::OnceLock;

use crate::FxBlend;
use crate::pack::KINDS;

// Crate-local copy of `crates/rune/src/shaders/clip.wgsl` (kept byte-identical by
// `tests::clip_wgsl_matches_rune`) so `rune-fx` builds without reaching outside its crate root
// under name-version vendoring (e.g. Nix `importCargoLock`) or `cargo package`, while keeping
// `rune-fx` free of a runtime dependency on `rune`.
#[cfg(not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(test))))]
pub(crate) const CLIP: &str = crate::wgsl::CLIP;
#[cfg(not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(test))))]
pub(crate) const COMMON: &str = crate::wgsl::COMMON;
pub(crate) const SOURCES: [(&str, &str); KINDS] = [
    ("glow", crate::wgsl::GLOW),
    ("pulse", crate::wgsl::PULSE),
    ("electric", crate::wgsl::ELECTRIC),
    ("fire", crate::wgsl::FIRE),
    ("distort", crate::wgsl::DISTORT),
    ("motion", crate::wgsl::MOTION),
    ("extras", crate::wgsl::EXTRAS),
    ("fill", crate::wgsl::FILL),
];

pub(crate) const BLENDS: usize = 2;
pub(crate) const WARM_SLOTS: usize = KINDS * BLENDS;

const _: () = {
    assert!(BLENDS > 0);
    assert!(WARM_SLOTS <= 128);
    assert!(KINDS == 0 || (KINDS - 1) * BLENDS + (BLENDS - 1) < 128);
};

/// Fixed 128-bit `(kind, blend)` set so `Pipes::warm` deduplicates without heap allocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WarmMask([u64; 2]);

impl WarmMask {
    #[inline]
    pub(crate) fn insert(&mut self, kind: usize, blend: usize) {
        debug_assert!(kind < KINDS && blend < BLENDS);
        let bit = kind * BLENDS + blend;
        self.0[bit >> 6] |= 1u64 << (bit & 63);
    }

    #[inline]
    pub(crate) const fn is_empty(self) -> bool {
        (self.0[0] | self.0[1]) == 0
    }

    /// Writes set `(kind, blend)` pairs in ascending order into `out` and returns the count.
    pub(crate) fn write_pairs(self, out: &mut [(usize, usize); WARM_SLOTS]) -> usize {
        let mut len = 0usize;
        for (word_idx, &word) in self.0.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                let bit = (word_idx << 6) | tz;
                out[len] = (bit / BLENDS, bit % BLENDS);
                len += 1;
                bits &= bits - 1;
            }
        }
        len
    }

    #[cfg(test)]
    pub(crate) fn from_raw_bits(bits: impl IntoIterator<Item = usize>) -> Self {
        let mut mask = Self::default();
        for bit in bits {
            assert!(bit < 128);
            mask.0[bit >> 6] |= 1u64 << (bit & 63);
        }
        mask
    }

    #[cfg(test)]
    pub(crate) fn raw_words(self) -> [u64; 2] {
        self.0
    }
}

/// The pipeline index for `blend`: premultiplied over, or screen.
pub(crate) fn blend_index(blend: FxBlend) -> usize {
    match blend {
        FxBlend::Screen => 1,
        FxBlend::Normal | FxBlend::Multiply | FxBlend::Overlay | FxBlend::SoftLight => 0,
    }
}

fn blend_state(index: usize) -> rune_gpu::BlendState {
    if index == 0 {
        return rune_gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING;
    }
    rune_gpu::BlendState {
        color: rune_gpu::BlendComponent {
            src_factor: rune_gpu::BlendFactor::One,
            dst_factor: rune_gpu::BlendFactor::OneMinusSrc,
            operation: rune_gpu::BlendOperation::Add,
        },
        alpha: rune_gpu::BlendComponent::OVER,
    }
}

/// One target format's pipelines, by family and blend.
pub(crate) struct Target {
    pub(crate) format: rune_gpu::TextureFormat,
    built: [[OnceLock<rune_gpu::RenderPipeline>; BLENDS]; KINDS],
}

/// What every pipeline is built from, and the formats they're built for.
pub(crate) struct Pipes {
    device: rune_gpu::Device,
    layout: rune_gpu::PipelineLayout,
    cache: Option<rune_gpu::PipelineCache>,
    modules: [OnceLock<rune_gpu::ShaderModule>; KINDS],
    targets: Vec<Target>,
}

impl Pipes {
    pub(crate) fn new(
        device: &rune_gpu::Device,
        layout: rune_gpu::PipelineLayout,
        format: rune_gpu::TextureFormat,
        cache: Option<rune_gpu::PipelineCache>,
    ) -> Pipes {
        let mut pipes = Pipes { device: device.clone(), layout, cache, modules: Default::default(), targets: Vec::new() };
        pipes.add(format);
        pipes
    }

    /// Makes room for `format`'s pipelines; none is built until a frame draws it.
    pub(crate) fn add(&mut self, format: rune_gpu::TextureFormat) {
        if !self.targets.iter().any(|t| t.format == format) {
            self.targets.push(Target { format, built: Default::default() });
        }
    }

    pub(crate) fn target(&self, format: rune_gpu::TextureFormat) -> Option<&Target> {
        self.targets.iter().find(|t| t.format == format)
    }

    /// `kind`'s pipeline for `target` and `blend` (an index from `blend_index`), built now if no
    /// frame has drawn it yet.
    pub(crate) fn get<'a>(&self, target: &'a Target, kind: usize, blend: usize) -> &'a rune_gpu::RenderPipeline {
        target.built[kind][blend].get_or_init(|| self.build(kind, blend, target.format))
    }

    /// Builds the pipelines `wanted` names for `format` that aren't built yet, in parallel when
    /// there's more than one.
    pub(crate) fn warm(&self, format: rune_gpu::TextureFormat, wanted: impl IntoIterator<Item = (usize, usize)>) {
        let Some(target) = self.target(format) else { return };
        let mut mask = WarmMask::default();
        for (k, b) in wanted {
            if target.built[k][b].get().is_none() {
                mask.insert(k, b);
            }
        }
        if mask.is_empty() {
            return;
        }
        let mut missing = [(0usize, 0usize); WARM_SLOTS];
        let count = mask.write_pairs(&mut missing);
        in_parallel(&missing[..count], |&(k, b)| {
            self.get(target, k, b);
        });
    }

    /// Every pipeline of every format added so far.
    pub(crate) fn warm_all(&self) {
        for t in &self.targets {
            self.warm(t.format, (0..KINDS).flat_map(|k| (0..BLENDS).map(move |b| (k, b))));
        }
    }

    /// How many pipelines are built, across formats.
    pub(crate) fn built(&self) -> usize {
        self.targets.iter().flat_map(|t| t.built.iter().flatten()).filter(|p| p.get().is_some()).count()
    }

    fn module(&self, kind: usize) -> &rune_gpu::ShaderModule {
        self.modules[kind].get_or_init(|| {
            let (name, src) = SOURCES[kind];
            #[cfg(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(test)))]
            let source = std::borrow::Cow::Borrowed(src);
            #[cfg(not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(test))))]
            // One exact-size allocation for the joined shader text, instead of `format!` regrowing
            // from zero capacity.
            let source = std::borrow::Cow::Owned([CLIP, "\n", COMMON, "\n", src].concat());
            self.device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
                label: Some(name),
                source: rune_gpu::ShaderSource::Wgsl(source),
            })
        })
    }

    fn build(&self, kind: usize, blend: usize, format: rune_gpu::TextureFormat) -> rune_gpu::RenderPipeline {
        let module = self.module(kind);
        self.device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
            label: Some(SOURCES[kind].0),
            layout: Some(&self.layout),
            vertex: rune_gpu::VertexState { module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: rune_gpu::PrimitiveState { topology: rune_gpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(rune_gpu::FragmentState {
                module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(rune_gpu::ColorTargetState { format, blend: Some(blend_state(blend)), write_mask: rune_gpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: self.cache.as_ref(),
        })
    }
}

/// A full-screen pass's pipelines, one per fragment entry point, all built (in parallel) the
/// first time one is needed.
pub(crate) struct Passes<const N: usize> {
    device: rune_gpu::Device,
    layout: rune_gpu::PipelineLayout,
    cache: Option<rune_gpu::PipelineCache>,
    label: &'static str,
    source: &'static str,
    entries: [&'static str; N],
    format: rune_gpu::TextureFormat,
    built: OnceLock<[rune_gpu::RenderPipeline; N]>,
}

impl<const N: usize> Passes<N> {
    pub(crate) fn new(
        device: &rune_gpu::Device,
        layout: rune_gpu::PipelineLayout,
        label: &'static str,
        source: &'static str,
        entries: [&'static str; N],
        format: rune_gpu::TextureFormat,
        cache: Option<rune_gpu::PipelineCache>,
    ) -> Self {
        Passes { device: device.clone(), layout, cache, label, source, entries, format, built: OnceLock::new() }
    }

    pub(crate) fn built(&self) -> usize {
        if self.built.get().is_some() { N } else { 0 }
    }

    pub(crate) fn get(&self) -> &[rune_gpu::RenderPipeline; N] {
        self.built.get_or_init(|| {
            let module = self.device.create_shader_module(rune_gpu::ShaderModuleDescriptor { label: Some(self.label), source: rune_gpu::ShaderSource::Wgsl(self.source.into()) });
            let slots: [OnceLock<rune_gpu::RenderPipeline>; N] = std::array::from_fn(|_| OnceLock::new());
            let indices: [usize; N] = std::array::from_fn(|i| i);
            in_parallel(&indices, |&i| {
                let entry = self.entries[i];
                let pipeline = self.device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
                    label: Some(if N == 1 { self.label } else { entry }),
                    layout: Some(&self.layout),
                    vertex: rune_gpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                    primitive: Default::default(),
                    depth_stencil: None,
                    multisample: Default::default(),
                    fragment: Some(rune_gpu::FragmentState {
                        module: &module,
                        entry_point: Some(entry),
                        compilation_options: Default::default(),
                        targets: &[Some(rune_gpu::ColorTargetState { format: self.format, blend: None, write_mask: rune_gpu::ColorWrites::ALL })],
                    }),
                    multiview_mask: None,
                    cache: self.cache.as_ref(),
                });
                slots[i].set(pipeline).ok();
            });
            slots.map(|s| s.into_inner().expect("built"))
        })
    }
}

/// Runs `f` on every item, the first on this thread and the rest on their own (Metal compiles
/// pipelines concurrently).
#[cfg(not(target_arch = "wasm32"))]
fn in_parallel<T: Sync>(items: &[T], f: impl Fn(&T) + Sync) {
    if let [first, rest @ ..] = items
        && !rest.is_empty()
    {
        let f = &f;
        std::thread::scope(|s| {
            for item in rest {
                s.spawn(move || f(item));
            }
            f(first);
        });
        return;
    }
    items.iter().for_each(f);
}

/// Runs `f` on every item one after another on wasm32, where there are no threads and wgpu's
/// browser handles are `!Sync`.
#[cfg(target_arch = "wasm32")]
fn in_parallel<T>(items: &[T], f: impl Fn(&T)) {
    items.iter().for_each(f);
}
