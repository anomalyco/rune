//! `UiArena`: PsychoScript builds `rune::El`s directly through zero-copy direct host functions,
//! with zero intermediate VNode tree. `view.Memo` wraps `rune::memo::memo_with_hash`,
//! `ui.virtualList` wraps `El::virtual_rows`, and frozen style objects (`Object.freeze`) are
//! decoded once per VM via [`Templates`].

pub(crate) mod atoms;
mod colors;
pub(crate) mod effects;
#[cfg(test)]
mod handle_tests;

pub(crate) use colors::ColorCache;
#[cfg(test)]
pub(crate) use colors::{COLOR_CACHE_CAP, MAX_COLOR_KEY_BYTES};
pub(crate) mod host;
pub(crate) mod motion;
pub(crate) mod nodes;
pub(crate) mod props;
mod retained;
pub(crate) mod rich;
pub(crate) mod rows;
pub(crate) mod values;
pub(crate) mod view;

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::bridge::{FnHandle, HostCtx, Val};
use rune::{Color, El, Tx};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::handle::{PinGuard, Record};
use crate::script::Inner;

/// Maps a colour token name to a `Color` for the current light or dark appearance.
pub type Palette = Rc<dyn Fn(&str, bool) -> Option<Color>>;

/// Rune's built-in `tok::theme` colours under kebab-case token names.
pub fn default_palette() -> Palette {
    let themes = [rune::tok::theme(false), rune::tok::theme(true)];
    Rc::new(move |name, dark| {
        let t = &themes[usize::from(dark)];
        Some(match name {
            "bg" => t.bg,
            "card" => t.card,
            "card-border" => t.card_border,
            "text" => t.text,
            "text-secondary" => t.text_secondary,
            "separator" => t.separator,
            "hover" => t.hover,
            "press" => t.press,
            "control-off" => t.control_off,
            "control-track" => t.control_track,
            "indicator" => t.indicator,
            _ => return None,
        })
    })
}

/// A pinned JS callback held by a rendered element (`onPress`, `onHover`, `renderRow`, etc.).
pub(crate) struct Callback {
    pub(crate) func: FnHandle,
    _guard: Rc<PinGuard>,
    pub(crate) vm: u64,
    pub(crate) tag: Option<u64>,
    pub(crate) script: Weak<Inner>,
}

/// Reports an unknown prop: hard error when `strict_props` is enabled, one-time warning otherwise.
pub(crate) fn unknown_prop(env: &Env, node: Option<&str>, name: &str) -> Result<(), String> {
    let escaped;
    let name = if name.contains('\0') {
        escaped = name.replace('\0', "\\0");
        escaped.as_str()
    } else {
        name
    };
    let message = match node {
        Some(node) => format!("ui.{node}: unknown prop `{name}`"),
        None => format!("unknown prop `{name}`"),
    };
    if env.strict_props {
        return Err(message);
    }
    env.warn_once(format!("{message} (ignored)"));
    Ok(())
}

pub(crate) type Resolved = Vec<(Box<str>, Color)>;

/// Per-render environment shared across all `ui.*` calls in one render pass.
pub(crate) struct Env {
    pub(crate) script: Weak<Inner>,
    pub(crate) vm: u64,
    pub(crate) render: u64,
    pub(crate) salt: u64,
    pub(crate) version: u64,
    pub(crate) dark: bool,
    pub(crate) reduced_motion: bool,
    pub(crate) event_tag: Option<u64>,
    pub(crate) strict_props: bool,
    pub(crate) memo_failed: Cell<bool>,
    pub(crate) palette: Palette,
    pub(crate) shadows: Option<crate::options::Shadows>,
    pub(crate) text: rune::TextStyle,
    pub(crate) weights: [f32; 4],
    pub(crate) prefix: Rc<str>,
    pub(crate) surface: Rc<str>,
    pub(crate) list_seq: Cell<u32>,
    pub(crate) each_seq: Cell<u32>,
    pub(crate) nodes: Rc<[host::HostNode]>,
    pub(crate) warned: Rc<RefCell<FxHashSet<String>>>,
    pub(crate) colors: Rc<RefCell<ColorCache>>,
    pub(crate) text_color: Cell<Option<Color>>,
    pub(crate) templates: Rc<RefCell<Templates>>,
    pub(crate) recording: RefCell<Option<Resolved>>,
}

/// Cache of nodes decoded from `Object.freeze(...)` style objects, keyed by `(obj_id, kind)`,
/// alongside parsed frozen style entries for custom [`host::HostNode`]s.
#[derive(Default)]
pub(crate) struct Templates {
    pub(super) nodes: FxHashMap<(u64, u8), Template>,
    pub(crate) host: host::HostTemplates,
}

pub(crate) const TEMPLATES_CAP: usize = 1024;

pub(crate) struct Template {
    el: El,
    under: El,
    pub(super) props: props::Props,
    dark: bool,
    reduced_motion: bool,
    pub(super) colors: Box<[(Box<str>, Color)]>,
    checked: Cell<u64>,
    pub(super) _pinned: Rc<PinGuard>,
}

#[allow(clippy::large_enum_variant)]
pub(crate) enum Reuse {
    Whole(El),
    Under(El, props::Props),
}

impl Templates {
    pub(crate) fn sync_salt(&mut self, salt: u64) {
        self.host.sync_salt(salt);
    }

    #[cfg_attr(not(test), allow(dead_code))]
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

    pub(crate) fn get(&self, key: (u64, u8), env: &Env, layered: bool) -> Option<Reuse> {
        let t = self.nodes.get(&key)?;
        if t.checked.get() != env.render {
            let holds = t.dark == env.dark
                && t.reduced_motion == env.reduced_motion
                && t.colors
                    .iter()
                    .all(|(n, c)| env.resolve(n).ok() == Some(*c));
            if !holds {
                return None;
            }
            t.checked.set(env.render);
        }
        Some(if layered {
            Reuse::Under(t.under.clone(), t.props.clone())
        } else {
            Reuse::Whole(t.el.clone())
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn put(
        &mut self,
        ctx: &mut HostCtx<'_>,
        style_val: Val,
        key: (u64, u8),
        env: &Env,
        el: El,
        under: El,
        props: props::Props,
        colors: Vec<(Box<str>, Color)>,
    ) {
        if self.nodes.len() >= TEMPLATES_CAP && !self.nodes.contains_key(&key) {
            self.nodes.clear();
        }
        let h = ctx.pin_val(style_val);
        let pinned = PinGuard::new(h.root(), env.vm, ctx.garbage());
        self.nodes.insert(
            key,
            Template {
                el,
                under,
                props,
                dark: env.dark,
                reduced_motion: env.reduced_motion,
                colors: colors.into_boxed_slice(),
                checked: Cell::new(env.render),
                _pinned: pinned,
            },
        );
    }
}

/// Type-erased event attachment functions specialized for the window's state type `S`.
pub(crate) struct Attach {
    pub(crate) press: fn(&mut El, Rc<Callback>, Option<Rc<str>>, Fields),
    pub(crate) middle: fn(El, Rc<Callback>, Option<Rc<str>>) -> El,
    pub(crate) drag: fn(El, Rc<Callback>, Option<Rc<str>>) -> El,
    pub(crate) link: fn(El, Rc<Callback>, Option<Rc<str>>) -> El,
    pub(crate) hover: fn(El, Rc<Callback>, Option<Rc<str>>) -> El,
    pub(crate) scroll: fn(El, Rc<Callback>, Option<Rc<str>>) -> El,
    pub(crate) rows: fn(El, rows::Spec) -> El,
    pub(crate) reload: fn(El, Weak<Inner>) -> El,
    pub(crate) copy: fn(El, Rc<str>) -> El,
}

pub(crate) type Fields = Rc<[(&'static str, crate::Data)]>;

pub(crate) fn attach<S: 'static>() -> &'static Attach {
    const {
        &Attach {
            press: press::<S>,
            middle: middle::<S>,
            drag: drag::<S>,
            link: link::<S>,
            hover: hover::<S>,
            scroll,
            rows: rows::attach::<S>,
            reload: reload::<S>,
            copy: copy::<S>,
        }
    }
}

fn press<S: 'static>(el: &mut El, cb: Rc<Callback>, key: Option<Rc<str>>, fields: Fields) {
    el.set_on_press(move |s: &mut S, tx: &mut rune::Tx| run_press(s, tx, &cb, key.clone(), &fields));
}

pub(crate) fn run_press<S: 'static>(
    s: &mut S,
    tx: &mut rune::Tx,
    cb: &Rc<Callback>,
    key: Option<Rc<str>>,
    fields: &Fields,
) {
    if let Some(script) = cb.script.upgrade() {
        let mods = tx.mods();
        let event = Event {
            fields: fields.clone(),
            ..Event::press(key, mods.shift, mods.alt, mods.cmd)
        };
        script.around_write(s, Some(tx), |tx| {
            let _ = script.handle(cb, event, tx);
        });
    }
}

fn middle<S: 'static>(el: El, cb: Rc<Callback>, key: Option<Rc<str>>) -> El {
    el.on_middle_press(move |s: &mut S, tx: &mut rune::Tx| {
        if let Some(script) = cb.script.upgrade() {
            let mods = tx.mods();
            let event = Event {
                kind: "middle-press",
                ..Event::press(key.clone(), mods.shift, mods.alt, mods.cmd)
            };
            script.around_write(s, Some(tx), |tx| {
                let _ = script.handle(&cb, event, tx);
            });
        }
    })
}

fn drag<S: 'static>(el: El, cb: Rc<Callback>, key: Option<Rc<str>>) -> El {
    el.on_drag(move |s: &mut S, d: &mut rune::Drag, tx: &mut rune::Tx| {
        if let Some(script) = cb.script.upgrade() {
            let mods = tx.mods();
            let phase = match d.phase {
                rune::Phase::Down => "down",
                rune::Phase::Move => "move",
                rune::Phase::Up => "up",
            };
            let norm = |p: f32, size: f32| {
                if size > 0.0 && p.is_finite() {
                    (p / size).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            };
            let report = DragReport {
                phase,
                x: d.x,
                y: d.y,
                fx: norm(d.x, d.w),
                fy: norm(d.y, d.h),
                dx: d.dx,
                dy: d.dy,
                cancelled: d.cancelled(),
            };
            let event = Event {
                kind: "drag",
                key: key.clone(),
                mods: Some((mods.shift, mods.alt, mods.cmd)),
                rows: None,
                entered: None,
                scroll: None,
                drag: Some(report),
                href: None,
                fields: Rc::new([]),
            };
            script.around_write(s, Some(tx), |tx| {
                let _ = script.handle(&cb, event, tx);
            });
        }
    })
}

fn link<S: 'static>(el: El, cb: Rc<Callback>, key: Option<Rc<str>>) -> El {
    el.on_link(move |s: &mut S, href: &str, tx: &mut rune::Tx| {
        if let Some(script) = cb.script.upgrade() {
            let mods = tx.mods();
            let event = Event {
                kind: "link",
                key: key.clone(),
                mods: Some((mods.shift, mods.alt, mods.cmd)),
                rows: None,
                entered: None,
                scroll: None,
                drag: None,
                href: Some(href.into()),
                fields: Rc::new([]),
            };
            script.around_write(s, Some(tx), |tx| {
                let _ = script.handle(&cb, event, tx);
            });
        }
    })
}

fn hover<S: 'static>(el: El, cb: Rc<Callback>, key: Option<Rc<str>>) -> El {
    el.on_hover_change(move |s: &mut S, on: bool, tx: &mut rune::Tx| {
        if let Some(script) = cb.script.upgrade() {
            let event = Event {
                kind: "hover",
                key: key.clone(),
                mods: None,
                rows: None,
                entered: Some(on),
                scroll: None,
                drag: None,
                href: None,
                fields: Rc::new([]),
            };
            script.around_write(s, Some(tx), |tx| {
                let _ = script.handle(&cb, event, tx);
            });
        }
    })
}

fn scroll(el: El, cb: Rc<Callback>, key: Option<Rc<str>>) -> El {
    el.bind_path(move |path, patch| {
        let path: Rc<str> = path.into();
        let cb = cb.clone();
        let key = key.clone();
        patch.on_scroll_offset(move |at| {
            if let Some(script) = cb.script.upgrade() {
                script.queue_scroll(&path, &cb, key.as_ref(), at);
            }
        });
    })
}

fn reload<S: 'static>(el: El, script: Weak<Inner>) -> El {
    el.on_press(move |s: &mut S, tx: &mut Tx| {
        if let Some(script) = script.upgrade() {
            script.around_write(s, Some(tx), |tx| {
                if let Some(tx) = tx {
                    script.reload_from_card(tx);
                }
            });
        }
    })
}

fn copy<S: 'static>(el: El, text: Rc<str>) -> El {
    el.on_press(move |_s: &mut S, tx: &mut Tx| {
        tx.copy(text.as_ref());
    })
}

/// Payload delivered to `onDrag` handlers.
#[derive(Clone, Copy)]
pub(crate) struct DragReport {
    pub(crate) phase: &'static str,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) fx: f32,
    pub(crate) fy: f32,
    pub(crate) dx: f32,
    pub(crate) dy: f32,
    pub(crate) cancelled: bool,
}

/// An owned `UiEvent` passed to JS event handlers (or deferred inside a [`crate::RoutedEvent`]).
pub(crate) struct Event {
    pub(crate) kind: &'static str,
    pub(crate) key: Option<Rc<str>>,
    pub(crate) mods: Option<(bool, bool, bool)>,
    pub(crate) rows: Option<(usize, usize)>,
    pub(crate) entered: Option<bool>,
    pub(crate) scroll: Option<rune::ScrollPos>,
    pub(crate) drag: Option<DragReport>,
    pub(crate) href: Option<Box<str>>,
    pub(crate) fields: Fields,
}

impl Event {
    pub(crate) fn press(key: Option<Rc<str>>, shift: bool, alt: bool, cmd: bool) -> Self {
        Event {
            kind: "press",
            key,
            mods: Some((shift, alt, cmd)),
            rows: None,
            entered: None,
            scroll: None,
            drag: None,
            href: None,
            fields: Rc::new([]),
        }
    }

    pub(crate) fn to_val(&self, ctx: &mut HostCtx<'_>) -> Val {
        let base = if self.drag.is_some() {
            13
        } else if self.scroll.is_some() {
            7
        } else {
            6
        };
        let cap = base + self.fields.len();
        Record::build(ctx, cap, |r| {
            r.str("kind", self.kind);
            if let Some(key) = self.key.as_deref() {
                r.str("key", key);
            }
            if let Some((shift, alt, cmd)) = self.mods {
                r.bool("shift", shift);
                r.bool("alt", alt);
                r.bool("mod", cmd);
            }
            if let Some((first, last)) = self.rows {
                r.val("first", Val::from(first));
                r.val("last", Val::from(last));
            }
            if let Some(entered) = self.entered {
                r.bool("entered", entered);
            }
            if let Some(at) = self.scroll {
                r.num("x", f64::from(at.offset[0]));
                r.num("y", f64::from(at.offset[1]));
                r.num("maxX", f64::from(at.max[0]));
                r.num("maxY", f64::from(at.max[1]));
                let fy = if at.max[1] > 0.0 && at.offset[1].is_finite() {
                    (at.offset[1] / at.max[1]).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                r.num("fy", f64::from(fy));
            }
            if let Some(d) = self.drag {
                r.str("phase", d.phase);
                r.num("x", f64::from(d.x));
                r.num("y", f64::from(d.y));
                r.num("fx", f64::from(d.fx));
                r.num("fy", f64::from(d.fy));
                r.num("dx", f64::from(d.dx));
                r.num("dy", f64::from(d.dy));
                r.bool("cancelled", d.cancelled);
            }
            if let Some(href) = self.href.as_deref() {
                r.str("href", href);
            }
            for (name, value) in self.fields.iter() {
                r.data(name, value);
            }
        })
    }
}

/// One render's built elements, addressed by generation-tagged 47-bit inline token handles (bit 47 reserved for UI handles).
pub(crate) struct Arena {
    slots: Vec<Option<El>>,
    generation: u64,
}

pub(crate) struct Frame {
    pub(crate) arena: Arena,
    pub(crate) attach: &'static Attach,
    pub(crate) env: Rc<Env>,
}

thread_local! {
    static FRAMES: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    static POOL: RefCell<Vec<Vec<Option<El>>>> = const { RefCell::new(Vec::new()) };
    static RENDERS: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn next_render() -> u64 {
    let n = RENDERS.get().wrapping_add(1);
    RENDERS.set(n);
    n
}

const SLOT_BITS: u32 = 20;
const SLOT_MASK: u64 = (1 << SLOT_BITS) - 1;
const GEN_BITS: u32 = 27;
const GEN_MASK: u64 = (1 << GEN_BITS) - 1; // 27-bit generation + 20-bit slot = 47 bits <= MAX_UI_HANDLE (bit 47 tags UI handles)
const MAX_HANDLE: u64 = (GEN_MASK << SLOT_BITS) | SLOT_MASK;
const _: () = assert!(MAX_HANDLE <= Val::MAX_UI_HANDLE);

#[inline]
pub(crate) const fn next_generation(cur: u64) -> u64 {
    let next = cur.wrapping_add(1) & GEN_MASK;
    if next == 0 { 1 } else { next }
}
/// Upper bound on pooled per-thread render arena buffers and per-buffer slot capacity so a large
/// burst render never pins multi-MiB `Vec<Option<El>>` allocations permanently.
pub(crate) const ARENA_POOL_MAX_BUFFERS: usize = 8;
pub(crate) const ARENA_POOL_MAX_SLOTS: usize = 1024;

pub(crate) fn clear_arena_pool() {
    POOL.try_with(|p| {
        let drained = {
            let Ok(mut pool) = p.try_borrow_mut() else {
                return;
            };
            std::mem::take(&mut *pool)
        };
        drop(drained);
    })
    .ok();
}

#[cfg(test)]
pub(crate) fn arena_pool_stats() -> (usize, usize) {
    POOL.with_borrow(|p| (p.len(), p.iter().map(Vec::capacity).max().unwrap_or(0)))
}

pub(crate) fn with_frame<R>(attach: &'static Attach, env: Rc<Env>, f: impl FnOnce() -> R) -> R {
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            if let Some(frame) = FRAMES.with_borrow_mut(Vec::pop) {
                let mut slots = frame.arena.slots;
                if slots.capacity() > ARENA_POOL_MAX_SLOTS {
                    return;
                }
                slots.clear();
                POOL.with_borrow_mut(|p| {
                    if p.len() < ARENA_POOL_MAX_BUFFERS {
                        p.push(slots);
                    }
                });
            }
        }
    }
    let generation = next_generation(GENERATION.get());
    GENERATION.set(generation);
    env.templates.borrow_mut().sync_salt(env.salt);
    let slots = POOL.with_borrow_mut(Vec::pop).unwrap_or_default();
    FRAMES.with_borrow_mut(|f| {
        f.push(Frame {
            arena: Arena { slots, generation },
            attach,
            env,
        })
    });
    let _pop = Pop;
    f()
}

pub(crate) fn top<R>(f: impl FnOnce(&mut Frame) -> R) -> Option<R> {
    FRAMES.with_borrow_mut(|frames| frames.last_mut().map(f))
}

impl Frame {
    pub(crate) fn put(&mut self, el: El) -> Result<u64, String> {
        self.arena.put(el)
    }

    pub(crate) fn take(&mut self, handle: u64) -> Result<El, String> {
        self.arena.take(handle)
    }
}

impl Arena {
    pub(crate) fn put(&mut self, el: El) -> Result<u64, String> {
        let slot = self.alloc(el)?;
        Ok(self.handle(slot))
    }

    pub(crate) fn alloc(&mut self, el: El) -> Result<usize, String> {
        let slot = self.slots.len();
        if (slot as u64) >= SLOT_MASK {
            return Err("more than a million nodes in one render".into());
        }
        self.slots.push(Some(el));
        Ok(slot)
    }

    pub(crate) fn handle(&self, slot: usize) -> u64 {
        (self.generation << SLOT_BITS) | ((slot as u64) + 1)
    }

    pub(crate) fn get_mut(&mut self, slot: usize) -> &mut El {
        self.slots[slot].get_or_insert_with(rune::el)
    }

    pub(crate) fn split(&mut self, slot: usize) -> (Slots<'_>, &mut El) {
        let (before, rest) = self.slots.split_at_mut(slot);
        let el = rest[0].get_or_insert_with(rune::el);
        (
            Slots {
                slots: before,
                generation: self.generation,
            },
            el,
        )
    }

    pub(crate) fn all(&mut self) -> Slots<'_> {
        Slots {
            slots: &mut self.slots,
            generation: self.generation,
        }
    }

    pub(crate) fn take(&mut self, handle: u64) -> Result<El, String> {
        self.all()
            .slot(handle)?
            .take()
            .ok_or_else(|| "a node can only be placed once".to_owned())
    }
}

pub(crate) struct Slots<'a> {
    slots: &'a mut [Option<El>],
    generation: u64,
}

impl Slots<'_> {
    pub(crate) fn slot(&mut self, handle: u64) -> Result<&mut Option<El>, String> {
        if (handle >> SLOT_BITS) != self.generation {
            return Err(
                "a node from an earlier render can't be reused; build it again or use view.Memo"
                    .into(),
            );
        }
        let Some(slot) = (handle & SLOT_MASK).checked_sub(1) else {
            return Err("not a ui node".to_owned());
        };
        self.slots
            .get_mut(slot as usize)
            .ok_or_else(|| "not a ui node".to_owned())
    }
}

/// Wraps a 47-bit arena handle into an inline, zero-allocation NaN-boxed UI [`Val::Token`] (bit 47 set).
#[inline]
pub(crate) const fn wrap_handle(handle: u64) -> Val {
    Val::ui_handle(handle)
}

/// Extracts the 47-bit arena handle from an internal UI [`Val::Token`], ignoring host tokens.
#[inline]
pub(crate) const fn unwrap_handle(v: Val) -> Option<u64> {
    v.as_ui_handle()
}

impl Env {
    pub(crate) fn resolve(&self, name: &str) -> Result<Color, String> {
        if let Some(c) = self.cached(name) {
            self.note(name, c);
            return Ok(c);
        }
        let c = if name.starts_with('#') {
            rune::color::hex(name)
                .ok_or_else(|| format!("{name} is not a #rrggbb or #rrggbbaa colour"))?
        } else if let Some(c) = (self.palette)(name, self.dark) {
            c
        } else {
            self.warn_once(format!("unknown colour {name}"));
            Color::TRANSPARENT
        };
        self.colors.borrow_mut().insert(name, self.render, c);
        self.note(name, c);
        Ok(c)
    }

    #[inline]
    fn note(&self, name: &str, c: Color) {
        let mut rec = self.recording.borrow_mut();
        if let Some(r) = rec.as_mut() {
            r.push((name.into(), c));
        }
    }

    #[inline]
    fn cached(&self, name: &str) -> Option<Color> {
        self.colors.borrow().get(name, self.render)
    }

    pub(crate) fn color(&self, name: &str) -> Option<Color> {
        if let Some(c) = self.cached(name) {
            self.note(name, c);
            return Some(c);
        }
        let c = (self.palette)(name, self.dark)?;
        self.colors.borrow_mut().insert(name, self.render, c);
        self.note(name, c);
        Some(c)
    }

    pub(crate) fn text_color(&self) -> Color {
        if let Some(c) = self.text_color.get() {
            let not_recording = self.recording.borrow().is_none();
            if not_recording {
                return c;
            }
        }
        let c = self.color("text").unwrap_or(if self.dark { Color::WHITE } else { Color::BLACK });
        self.text_color.set(Some(c));
        c
    }

    pub(crate) fn warn_once(&self, message: String) {
        let inserted = self.warned.borrow_mut().insert(message.clone());
        if inserted && let Some(script) = self.script.upgrade() {
            script.log(crate::LogLevel::Warn, &message);
        }
    }

    /// Pins a callable JS value as an auto-unpinning [`Callback`].
    pub(crate) fn reference(&self, ctx: &mut HostCtx<'_>, val: Val) -> Option<Rc<Callback>> {
        let func = ctx.pin_fn(val)?;
        Some(Rc::new(Callback {
            func,
            _guard: PinGuard::new(Some(func.root()), self.vm, ctx.garbage()),
            vm: self.vm,
            tag: self.event_tag,
            script: self.script.clone(),
        }))
    }
}
