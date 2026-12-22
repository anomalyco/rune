//! Deferred `crate::math::collect` scoping and readiness versioning for lazily built
//! windowed Markdown blocks and GFM table rows.

#[cfg(feature = "math")]
use std::rc::Rc;

use crate::markdown::{Block, Source, Table, memo};
#[cfg(feature = "math")]
use crate::markdown::{Inline, Style};

/// Captured math-collection key passed from view build into lazy `VirtualList` row builders.
#[derive(Clone, Default)]
pub(in crate::markdown) struct WindowMathScope {
    #[cfg(feature = "math")]
    key: Option<Rc<str>>,
}

impl WindowMathScope {
    /// Captures the active `math::collect` key (if any) and readiness version when
    /// `may_have_math` is `true`; returns a no-op scope and version `0` otherwise.
    #[inline]
    pub(in crate::markdown) fn capture(may_have_math: bool) -> (Self, u64) {
        #[cfg(feature = "math")]
        {
            if !may_have_math {
                return (Self { key: None }, 0);
            }
            let key = crate::math::current_collect_key();
            let ver = match &key {
                Some(k) => crate::math::version(k),
                None => crate::math::generation(),
            };
            (Self { key }, ver)
        }
        #[cfg(not(feature = "math"))]
        {
            let _ = may_have_math;
            (Self {}, 0)
        }
    }

    /// Runs a lazy row builder inside the captured deferred collection scope (if any).
    #[inline]
    pub(in crate::markdown) fn run<R>(&self, f: impl FnOnce() -> R) -> R {
        #[cfg(feature = "math")]
        if let Some(key) = &self.key {
            return crate::math::with_deferred_collect(key, f);
        }
        f()
    }
}

#[cfg(feature = "math")]
#[inline]
fn inline_has_math(inl: &Inline) -> bool {
    inl.spans.iter().any(|&(_, _, st)| st == Style::Math)
}

#[cfg(feature = "math")]
fn table_has_inline_math(t: &Table) -> bool {
    t.head.iter().any(inline_has_math) || t.rows.iter().any(|row| row.iter().any(inline_has_math))
}

#[cfg(feature = "math")]
fn block_has_inline_math(root: &Block) -> bool {
    let mut stack = vec![root];
    while let Some(block) = stack.pop() {
        match block {
            Block::Para(inl) | Block::Heading(_, inl) if inline_has_math(inl) => return true,
            Block::Table(t) if table_has_inline_math(t) => return true,
            Block::Quote(inner) => stack.extend(inner.iter()),
            Block::List { items, .. } => {
                for item in items {
                    stack.extend(item.iter());
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether `block` contains any inline math span or closed display-math code fence.
#[inline]
pub(super) fn block_has_math(block: &Block, pre: Option<&memo::PreBlock>, sources: &[Source]) -> bool {
    #[cfg(feature = "math")]
    {
        let inline = match pre {
            Some(p) => p.flags & memo::HAS_MATH != 0,
            None => block_has_inline_math(block),
        };
        inline || sources.iter().any(|s| !s.open && crate::math::is_math_fence(s.lang.as_deref()))
    }
    #[cfg(not(feature = "math"))]
    {
        let _ = (block, pre, sources);
        false
    }
}

/// Whether `t` contains any inline math span in its header or body cells.
#[inline]
pub(in crate::markdown) fn table_has_math(t: &Table, pre_block: Option<&memo::PreBlock>) -> bool {
    #[cfg(feature = "math")]
    {
        match pre_block {
            Some(p) => p.flags & memo::HAS_MATH != 0,
            None => table_has_inline_math(t),
        }
    }
    #[cfg(not(feature = "math"))]
    {
        let _ = (t, pre_block);
        false
    }
}
