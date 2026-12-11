//! Serializable layout memory kept across streaming diagram frames (`render_streaming`), shared
//! between native steady layout, the browser `wasm32` scene cache, and the `mermaid.wasm` wire
//! protocol.

/// What one layout leaves for the next build of a longer source to hold to, in the layout's
/// own axes, which stay put while the diagram streams in.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SteadyMemo {
    /// Each node's rank.
    pub rank: Vec<usize>,
    /// Each node's centre along its rank (`None` for one new since the last build). The next
    /// build places it there or further on.
    pub along: Vec<Option<f32>>,
    /// Each rank's centre across the ranks.
    pub depth: Vec<f32>,
    /// Each node's name (empty: known by index).
    pub ids: Vec<String>,
}

/// What a streaming build laid out, one [`SteadyMemo`] per layout in the order it ran them,
/// whether a horizontal diagram turned upright, and how big it drew.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SteadyMemory {
    pub(crate) layouts: Vec<SteadyMemo>,
    pub(crate) turned: bool,
    /// The top left corner it was drawn from, in its layouts' points.
    pub(crate) origin: Option<[f32; 2]>,
    /// The size the scene was drawn at.
    pub size: [f32; 2],
}

impl SteadyMemory {
    /// About how many bytes it holds, for a cache's budget.
    pub(crate) fn heap_bytes(&self) -> usize {
        let memo = |m: &SteadyMemo| {
            std::mem::size_of::<SteadyMemo>()
                + std::mem::size_of_val(m.rank.as_slice())
                + std::mem::size_of_val(m.along.as_slice())
                + std::mem::size_of_val(m.depth.as_slice())
                + m.ids
                    .iter()
                    .map(|id| std::mem::size_of::<String>() + id.len())
                    .sum::<usize>()
        };
        std::mem::size_of::<SteadyMemory>() + self.layouts.iter().map(memo).sum::<usize>()
    }
}
