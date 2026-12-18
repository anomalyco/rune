//! Argument marshalling for calls into pinned JS functions.

use crate::Data;
use crate::bridge::{HostCtx, Val};

pub(super) trait JsArgs {
    fn with_vals<R>(
        self,
        ctx: &mut HostCtx<'_>,
        f: impl FnOnce(&mut HostCtx<'_>, &[Val]) -> R,
    ) -> R;
}

impl JsArgs for &[Data] {
    fn with_vals<R>(
        self,
        ctx: &mut HostCtx<'_>,
        f: impl FnOnce(&mut HostCtx<'_>, &[Val]) -> R,
    ) -> R {
        with_data_vals(ctx, self, f)
    }
}

/// Maximum number of arguments stored inline on the stack before spilling to a `Vec`.
pub(super) const INLINE_DATA_ARGS: usize = 8;

/// Stack storage for up to [`INLINE_DATA_ARGS`] [`Data`] items, spilling to a [`Vec`] only for
/// longer argument lists. Unused inline slots hold `Data::Nil` (a zero-allocation unit variant)
/// so callers borrow a contiguous `&[Data]` slice without `unsafe`.
pub(crate) enum DataArgs {
    Inline {
        items: [Data; INLINE_DATA_ARGS],
        len: usize,
    },
    Heap(Vec<Data>),
}

impl DataArgs {
    #[inline]
    pub(crate) fn as_slice(&self) -> &[Data] {
        match self {
            Self::Inline { items, len } => &items[..*len],
            Self::Heap(vec) => vec.as_slice(),
        }
    }
}

impl FromIterator<Data> for DataArgs {
    fn from_iter<T: IntoIterator<Item = Data>>(iter: T) -> Self {
        let mut iter = iter.into_iter();
        let mut items = [const { Data::Nil }; INLINE_DATA_ARGS];
        let mut len = 0;
        for slot in &mut items {
            let Some(item) = iter.next() else {
                break;
            };
            *slot = item;
            len += 1;
        }
        if len < INLINE_DATA_ARGS {
            return Self::Inline { items, len };
        }
        let Some(extra) = iter.next() else {
            return Self::Inline { items, len };
        };
        let (lower, _) = iter.size_hint();
        let mut vec = Vec::with_capacity((INLINE_DATA_ARGS + 1).saturating_add(lower));
        vec.extend(items);
        vec.push(extra);
        vec.extend(iter);
        Self::Heap(vec)
    }
}

pub(super) struct BuildArgs<F>(pub(super) F);

impl<A, F> JsArgs for BuildArgs<F>
where
    A: AsRef<[Val]>,
    F: FnOnce(&mut HostCtx<'_>) -> A,
{
    fn with_vals<R>(
        self,
        ctx: &mut HostCtx<'_>,
        f: impl FnOnce(&mut HostCtx<'_>, &[Val]) -> R,
    ) -> R {
        let js_args = (self.0)(ctx);
        f(ctx, js_args.as_ref())
    }
}

pub(crate) fn with_data_vals<R>(
    ctx: &mut HostCtx<'_>,
    args: &[Data],
    f: impl FnOnce(&mut HostCtx<'_>, &[Val]) -> R,
) -> R {
    if args.len() <= INLINE_DATA_ARGS {
        let mut js_args = [Val::UNDEFINED; INLINE_DATA_ARGS];
        for (dst, a) in js_args[..args.len()].iter_mut().zip(args) {
            *dst = a.to_val(ctx);
        }
        f(ctx, &js_args[..args.len()])
    } else {
        let js_args: Vec<Val> = args.iter().map(|a| a.to_val(ctx)).collect();
        f(ctx, &js_args)
    }
}
