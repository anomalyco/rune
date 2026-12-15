//! Per-VM cache of decoded `Object.freeze(...)` style objects (`Templates`), with lazy secondary
//! `El` materialization so unlayered templates store one inline `El` and zero `under`/`Props`.

use std::cell::Cell;
use std::rc::Rc;

use crate::bridge::{HostCtx, Val};
use crate::handle::PinGuard;
use rune::El;
use rune_core::fx::FxHashMap;

use super::{Attach, Env, RecordedColor, host, props};

pub(crate) const TEMPLATES_CAP: usize = 1024;

/// Unfinished `El` + deferred `Props` stored on demand only when a frozen style object is used
/// with an override props layer (`ui.row(STYLE, { key }, children)`) or `ui.rich(items, STYLE)`.
pub(super) struct UnderTemplate {
    pub(super) el: El,
    pub(super) props: props::Props,
}

/// Explicit state machine for a cached frozen style template: starts in whichever mode first
/// populated it (`Whole` or `Under`) and upgrades in place to `Both` only if the other mode hits.
pub(super) enum TemplateBody {
    Whole(El),
    Under(Box<UnderTemplate>),
    Both {
        whole: El,
        under: Box<UnderTemplate>,
    },
}

impl TemplateBody {
    fn insert_whole(&mut self, whole: El) {
        let prev = std::mem::replace(self, TemplateBody::Whole(rune::el()));
        *self = match prev {
            TemplateBody::Whole(_) => TemplateBody::Whole(whole),
            TemplateBody::Under(under) | TemplateBody::Both { under, .. } => {
                TemplateBody::Both { whole, under }
            }
        };
    }

    /// Owned Rust-heap bytes beneath `self` (excluding `size_of::<TemplateBody>()`).
    pub(super) fn retained_bytes(&self) -> usize {
        match self {
            TemplateBody::Whole(_) => 0,
            TemplateBody::Under(u) | TemplateBody::Both { under: u, .. } => {
                std::mem::size_of::<UnderTemplate>().saturating_add(u.props.retained_bytes())
            }
        }
    }
}

pub(crate) struct Template {
    pub(super) body: TemplateBody,
    dark: bool,
    reduced_motion: bool,
    pub(super) colors: Box<[(Box<str>, RecordedColor)]>,
    checked: Cell<u64>,
    pub(super) _pinned: Rc<PinGuard>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Template>() <= std::mem::size_of::<El>() + 64);

impl Template {
    fn merge_colors(&mut self, extra: Vec<(Box<str>, RecordedColor)>) {
        if extra.is_empty() {
            return;
        }
        let mut combined: Vec<(Box<str>, RecordedColor)> = Vec::new();
        for (name, color) in extra {
            let exists = self
                .colors
                .iter()
                .any(|(n, c)| n.as_ref() == name.as_ref() && *c == color)
                || combined
                    .iter()
                    .any(|(n, c)| n.as_ref() == name.as_ref() && *c == color);
            if !exists {
                if combined.is_empty() {
                    combined.reserve(self.colors.len() + 1);
                    combined.extend_from_slice(&self.colors);
                }
                combined.push((name, color));
            }
        }
        if !combined.is_empty() {
            self.colors = combined.into_boxed_slice();
        }
    }
}

fn dedup_colors(colors: &mut Vec<(Box<str>, RecordedColor)>) {
    if colors.len() <= 1 {
        return;
    }
    let mut write = 0usize;
    for read in 0..colors.len() {
        let dup = colors[..write].iter().any(|(name, color)| {
            name.as_ref() == colors[read].0.as_ref() && *color == colors[read].1
        });
        if !dup {
            if write != read {
                colors.swap(write, read);
            }
            write += 1;
        }
    }
    colors.truncate(write);
}

#[allow(clippy::large_enum_variant)]
pub(crate) enum Reuse {
    Whole(El),
    Under(El, props::Props),
}

/// Cache of nodes decoded from `Object.freeze(...)` style objects, keyed by `(obj_id, kind)`,
/// alongside parsed frozen style entries for custom [`host::HostNode`]s.
#[derive(Default)]
pub(crate) struct Templates {
    pub(super) nodes: FxHashMap<(u64, u8), Template>,
    pub(crate) host: host::HostTemplates,
}

impl Templates {
    pub(crate) fn sync_salt(&mut self, salt: u64) {
        self.host.sync_salt(salt);
    }

    #[cfg_attr(not(all(test, feature = "compiler")), allow(dead_code))]
    pub(crate) fn clear(&mut self) {
        self.nodes.clear();
        self.host.clear();
    }

    /// Prunes cached templates built for another theme/motion mode and shrinks sparse tables with
    /// 2× hysteresis (and to 0 when empty) while keeping every active frozen template warm.
    pub(crate) fn trim(&mut self, dark: bool, reduced_motion: bool) {
        self.nodes
            .retain(|_, t| t.dark == dark && t.reduced_motion == reduced_motion);
        if self.nodes.is_empty() {
            if self.nodes.capacity() > 0 {
                self.nodes.shrink_to_fit();
            }
        } else {
            let cap = self.nodes.len().saturating_mul(2).max(16);
            if self.nodes.capacity() > cap {
                self.nodes.shrink_to(cap);
            }
        }
        self.host.trim();
    }

    fn is_valid(t: &Template, env: &Env) -> bool {
        if t.checked.get() == env.render {
            return true;
        }
        let holds = t.dark == env.dark
            && t.reduced_motion == env.reduced_motion
            && t.colors.iter().all(|(n, expected)| match *expected {
                RecordedColor::Resolved(c) => env.resolve(n).ok() == Some(c),
                RecordedColor::Optional(opt) => env.color(n) == opt,
            });
        if holds {
            t.checked.set(env.render);
        }
        holds
    }

    pub(crate) fn get(
        &mut self,
        key: (u64, u8),
        env: &Env,
        layered: bool,
        is_text: bool,
        attach: &'static Attach,
    ) -> Option<Reuse> {
        let t = self.nodes.get_mut(&key)?;
        if !Self::is_valid(t, env) {
            return None;
        }
        if layered {
            return match &t.body {
                TemplateBody::Under(u) | TemplateBody::Both { under: u, .. } => {
                    Some(Reuse::Under(u.el.clone(), u.props.clone()))
                }
                TemplateBody::Whole(_) => None,
            };
        }
        let (mut whole, props) = match &t.body {
            TemplateBody::Whole(el) | TemplateBody::Both { whole: el, .. } => {
                return Some(Reuse::Whole(el.clone()));
            }
            TemplateBody::Under(u) => (u.el.clone(), u.props.clone()),
        };
        *env.recording.borrow_mut() = Some(Vec::new());
        props.finish(&mut whole, env, is_text, None, attach);
        let finish_colors = env.recording.take();
        let ret = whole.clone();
        t.body.insert_whole(whole);
        if let Some(finish_colors) = finish_colors {
            t.merge_colors(finish_colors);
        }
        Some(Reuse::Whole(ret))
    }

    pub(crate) fn put_whole(
        &mut self,
        ctx: &mut HostCtx<'_>,
        style_val: Val,
        key: (u64, u8),
        env: &Env,
        whole: El,
        mut colors: Vec<(Box<str>, RecordedColor)>,
    ) {
        dedup_colors(&mut colors);
        if let Some(existing) = self.nodes.get_mut(&key)
            && Self::is_valid(existing, env)
        {
            existing.body = TemplateBody::Whole(whole);
            existing.colors = colors.into_boxed_slice();
            existing.checked.set(env.render);
            return;
        }
        self.insert_fresh(ctx, style_val, key, env, TemplateBody::Whole(whole), colors);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn put_under(
        &mut self,
        ctx: &mut HostCtx<'_>,
        style_val: Val,
        key: (u64, u8),
        env: &Env,
        under: El,
        props: props::Props,
        mut colors: Vec<(Box<str>, RecordedColor)>,
        is_text: bool,
        attach: &'static Attach,
    ) {
        let under = Box::new(UnderTemplate { el: under, props });
        if let Some(existing) = self.nodes.get_mut(&key)
            && Self::is_valid(existing, env)
        {
            // Derive `whole` from the fresh `(under, props)` snapshot rather than keeping an older
            // `Whole` entry so shallow-frozen objects with mutated nested arrays/objects stay
            // coherent between `ui.box(STYLE)` and `ui.box(STYLE, {})`.
            let mut whole = under.el.clone();
            let finish_props = under.props.clone();
            *env.recording.borrow_mut() = Some(Vec::new());
            finish_props.finish(&mut whole, env, is_text, None, attach);
            if let Some(finish_colors) = env.recording.take() {
                colors.extend(finish_colors);
            }
            dedup_colors(&mut colors);
            existing.body = TemplateBody::Both { whole, under };
            existing.colors = colors.into_boxed_slice();
            existing.checked.set(env.render);
            return;
        }
        dedup_colors(&mut colors);
        self.insert_fresh(ctx, style_val, key, env, TemplateBody::Under(under), colors);
    }

    fn insert_fresh(
        &mut self,
        ctx: &mut HostCtx<'_>,
        style_val: Val,
        key: (u64, u8),
        env: &Env,
        body: TemplateBody,
        colors: Vec<(Box<str>, RecordedColor)>,
    ) {
        if self.nodes.len() >= TEMPLATES_CAP && !self.nodes.contains_key(&key) {
            self.nodes.clear();
        }
        let h = ctx.pin_val(style_val);
        let pinned = PinGuard::new(h.root(), env.vm, ctx.garbage());
        self.nodes.insert(
            key,
            Template {
                body,
                dark: env.dark,
                reduced_motion: env.reduced_motion,
                colors: colors.into_boxed_slice(),
                checked: Cell::new(env.render),
                _pinned: pinned,
            },
        );
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
    pub(crate) fn body_counts(&self) -> (usize, usize, usize) {
        let (mut whole, mut under, mut both) = (0, 0, 0);
        for t in self.nodes.values() {
            match t.body {
                TemplateBody::Whole(_) => whole += 1,
                TemplateBody::Under(_) => under += 1,
                TemplateBody::Both { .. } => both += 1,
            }
        }
        (whole, under, both)
    }
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "templates_tests.rs"]
mod tests;
