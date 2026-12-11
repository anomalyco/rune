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

pub(super) struct BuildArgs<F>(pub(super) F);

impl<F: FnOnce(&mut HostCtx<'_>) -> Vec<Val>> JsArgs for BuildArgs<F> {
    fn with_vals<R>(
        self,
        ctx: &mut HostCtx<'_>,
        f: impl FnOnce(&mut HostCtx<'_>, &[Val]) -> R,
    ) -> R {
        let js_args = (self.0)(ctx);
        f(ctx, &js_args)
    }
}

fn with_data_vals<R>(
    ctx: &mut HostCtx<'_>,
    args: &[Data],
    f: impl FnOnce(&mut HostCtx<'_>, &[Val]) -> R,
) -> R {
    if args.len() <= 8 {
        let mut js_args = [Val::UNDEFINED; 8];
        for (dst, a) in js_args[..args.len()].iter_mut().zip(args) {
            *dst = a.to_val(ctx);
        }
        f(ctx, &js_args[..args.len()])
    } else {
        let js_args: Vec<Val> = args.iter().map(|a| a.to_val(ctx)).collect();
        f(ctx, &js_args)
    }
}
