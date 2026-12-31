//! Builds an element from its content, style layers, and children.

use std::rc::Rc;

use rune::{El, TextStr, text};

use super::{ChildSource, Children};
use crate::bridge::{HostCtx, Val};
use crate::ui::props::{Atom, Props};
use crate::ui::{Callback, Env, Frame, Reuse, rich, top, unknown_prop, wrap_handle};

pub(crate) enum Base<'a> {
    Box(fn() -> El, u8),
    Text(TextStr),
    Rich(ChildSource<'a>),
}

#[derive(Clone, Copy)]
pub(crate) struct Layers {
    pub(crate) style: Option<Val>,
    pub(crate) props: Option<Val>,
}

impl Layers {
    pub(crate) const NONE: Layers = Layers {
        style: None,
        props: None,
    };

    pub(crate) fn one(v: Val) -> Self {
        Layers {
            style: Some(v),
            props: None,
        }
    }
}

/// Builds a `ui.rich(items, ...)` node from the segment array `items`.
pub(crate) fn build_rich(ctx: &mut HostCtx<'_>, items: Val, layers: Layers) -> Result<Val, String> {
    build(
        ctx,
        Base::Rich(ChildSource::JsArray(items)),
        layers,
        ChildSource::None,
    )
}

pub(crate) fn build(
    ctx: &mut HostCtx<'_>,
    base: Base<'_>,
    layers: Layers,
    children: ChildSource<'_>,
) -> Result<Val, String> {
    let Some(handle) = top(|frame| -> Result<u64, String> {
        let is_text = matches!(base, Base::Text(_) | Base::Rich(_));
        let is_rich = matches!(base, Base::Rich(_));
        let kind = match base {
            Base::Box(_, kind) => kind,
            Base::Text(_) | Base::Rich(_) => u8::MAX,
        };
        let Frame { arena, attach, env, staged_scrolls, .. } = frame;
        // Decode `ui.rich` segments before any template colour recording begins.
        let (box_fn, text_content, rich) = match base {
            Base::Box(f, _) => (Some(f), None, None),
            Base::Text(s) => (None, Some(s), None),
            Base::Rich(items) => {
                let (s, r) = rich::read_segments(ctx, items, env)?;
                (None, Some(s), Some(r))
            }
        };
        let layered = layers.props.is_some() || is_rich;
        let template = layers
            .style
            .filter(|&s| ctx.obj_is_frozen(s))
            .and_then(|s| ctx.obj_id(s).map(|id| (id, kind)));
        let reused = template.and_then(|key| {
            env.templates
                .borrow_mut()
                .get(key, env, layered, is_text, attach)
        });

        let (slot, pending) = match reused {
            Some(Reuse::Whole(mut el)) => {
                if let Some(s) = text_content {
                    el.set_content(s);
                }
                (arena.alloc(el)?, None)
            }
            Some(Reuse::Under(mut el, mut p)) => {
                if let Some(s) = text_content {
                    el.set_content(s);
                }
                let slot = arena.alloc(el)?;
                let press =
                    decode_props(ctx, layers.props, env, is_text, &mut p, arena.get_mut(slot))?;
                (slot, Some((p, press)))
            }
            None => {
                let slot = arena.alloc(match (box_fn, text_content) {
                    (Some(f), _) => f(),
                    (None, Some(s)) => text(s).dir(rune::Direction::Auto),
                    (None, None) => rune::el(),
                })?;
                let mut p = Props::new(env);
                if template.is_some() {
                    *env.recording.borrow_mut() = Some(Vec::new());
                }
                let decoded =
                    decode_props(ctx, layers.style, env, is_text, &mut p, arena.get_mut(slot));
                let mut press = match decoded {
                    Ok(press) => press,
                    Err(err) => {
                        env.recording.take();
                        return Err(err);
                    }
                };
                let has_cb = p
                    .on_hover
                    .as_ref()
                    .or(p.on_middle_press.as_ref())
                    .or(p.on_drag.as_ref())
                    .or(p.on_link.as_ref())
                    .or(p.on_scroll.as_ref());
                let can_cache = press.is_none() && has_cb.is_none() && !p.uncacheable;
                if can_cache && let (Some(key), Some(style_val)) = (template, layers.style) {
                    if layered {
                        if let Some(colors) = env.recording.take() {
                            let mut under = arena.get_mut(slot).clone();
                            if is_text {
                                under.set_content("");
                            }
                            env.templates.borrow_mut().put_under(
                                ctx,
                                style_val,
                                key,
                                env,
                                under,
                                p.clone(),
                                colors,
                                is_text,
                                attach,
                            );
                        }
                        if let Some(own) = decode_props(
                            ctx,
                            layers.props,
                            env,
                            is_text,
                            &mut p,
                            arena.get_mut(slot),
                        )? {
                            press = Some(own);
                        }
                        (slot, Some((p, press)))
                    } else {
                        // Unlayered hit: finish once onto the live element and cache only `Whole`,
                        // avoiding eager `under` + `Props` clones and a second `finish` pass.
                        p.finish(arena.get_mut(slot), env, is_text, None, attach);
                        if let Some(colors) = env.recording.take() {
                            let mut whole = arena.get_mut(slot).clone();
                            if is_text {
                                whole.set_content("");
                            }
                            env.templates
                                .borrow_mut()
                                .put_whole(ctx, style_val, key, env, whole, colors);
                        }
                        (slot, None)
                    }
                } else {
                    env.recording.take();
                    if let Some(own) =
                        decode_props(ctx, layers.props, env, is_text, &mut p, arena.get_mut(slot))?
                    {
                        press = Some(own);
                    }
                    (slot, Some((p, press)))
                }
            }
        };

        if !matches!(children, ChildSource::None) {
            let (slots, el) = arena.split(slot);
            let mut failed = None;
            el.extend_children(Children::new(ctx, children, slots, env, &mut failed));
            crate::ui::reparent_taken_scrolls(arena, staged_scrolls, slot);
            if let Some(message) = failed {
                return Err(message);
            }
        }
        let mut rich_default_color = None;
        if let Some((p, press)) = pending {
            if rich.is_some() {
                rich_default_color = Some(p.resolved_text_color(env));
            }
            let had_key = p.key.is_some();
            let el = arena.get_mut(slot);
            if let Some(axes) = p.finish_unwrapped(el, env, is_text, press, attach)
                && !is_text
                && env.scroll_wrap.is_some()
            {
                if !had_key {
                    el.set_key(env.next_scroll_key());
                }
                let taken = std::mem::replace(el, rune::el());
                *el = env.wrap_scroll(taken, axes);
            }
        }
        if let Some(rich) = rich {
            rich.apply(
                arena.get_mut(slot),
                rich_default_color.unwrap_or_else(|| env.text_color()),
            );
        }
        Ok(arena.handle(slot))
    }) else {
        return Err("ui nodes can only be built while rendering".into());
    };
    Ok(wrap_handle(handle?))
}

/// Decodes an optional props object onto `el` and returns its pinned `onPress` callback if set.
fn decode_props(
    ctx: &mut HostCtx<'_>,
    props_val: Option<Val>,
    env: &Env,
    is_text: bool,
    p: &mut Props,
    el: &mut El,
) -> Result<Option<Rc<Callback>>, String> {
    let Some(obj) = props_val else {
        return Ok(None);
    };
    let mut press_val: Option<Val> = None;
    let mut hover_val: Option<Val> = None;
    let mut middle_val: Option<Val> = None;
    let mut drag_val: Option<Val> = None;
    let mut link_val: Option<Val> = None;
    let mut scroll_val: Option<Val> = None;
    let mut err: Option<String> = None;

    ctx.obj_for_each_ui_prop(obj, |atom, name, val| {
        if err.is_some() {
            return;
        }
        match atom {
            Some(Atom::OnPress) => {
                if ctx.is_fn(val) {
                    press_val = Some(val);
                } else if !val.is_nullish() {
                    err = Some(format!(
                        "onPress must be a function, got {}",
                        ctx.type_name(val)
                    ));
                }
            }
            Some(Atom::OnHover) => {
                if ctx.is_fn(val) {
                    hover_val = Some(val);
                } else if !val.is_nullish() {
                    err = Some(format!(
                        "onHover must be a function, got {}",
                        ctx.type_name(val)
                    ));
                }
            }
            Some(Atom::OnMiddlePress) => {
                if ctx.is_fn(val) {
                    middle_val = Some(val);
                } else if !val.is_nullish() {
                    err = Some(format!(
                        "onMiddlePress must be a function, got {}",
                        ctx.type_name(val)
                    ));
                }
            }
            Some(Atom::OnDrag) => {
                if ctx.is_fn(val) {
                    drag_val = Some(val);
                } else if !val.is_nullish() {
                    err = Some(format!(
                        "onDrag must be a function, got {}",
                        ctx.type_name(val)
                    ));
                }
            }
            Some(Atom::OnLink) => {
                if ctx.is_fn(val) {
                    link_val = Some(val);
                } else if !val.is_nullish() {
                    err = Some(format!(
                        "onLink must be a function, got {}",
                        ctx.type_name(val)
                    ));
                }
            }
            Some(Atom::OnScroll) => {
                if ctx.is_fn(val) {
                    scroll_val = Some(val);
                } else if !val.is_nullish() {
                    err = Some(format!(
                        "onScroll must be a function, got {}",
                        ctx.type_name(val)
                    ));
                }
            }
            Some(atom) => {
                if let Err(e) = p.decode_val(el, ctx, atom, val, env, is_text) {
                    err = Some(e);
                }
            }
            None => {
                if let Err(e) = unknown_prop(env, None, name) {
                    err = Some(e);
                }
            }
        }
    });

    if let Some(e) = err {
        return Err(e);
    }
    if let Some(v) = hover_val {
        p.on_hover = env.reference(ctx, v);
    }
    if let Some(v) = middle_val {
        p.on_middle_press = env.reference(ctx, v);
    }
    if let Some(v) = drag_val {
        p.on_drag = env.reference(ctx, v);
    }
    if let Some(v) = link_val {
        p.on_link = env.reference(ctx, v);
    }
    if let Some(v) = scroll_val {
        p.on_scroll = env.reference(ctx, v);
    }
    Ok(press_val.and_then(|v| env.reference(ctx, v)))
}
