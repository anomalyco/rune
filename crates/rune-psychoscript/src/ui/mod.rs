//! `UiArena`: PsychoScript builds `rune::El`s directly through zero-copy direct host functions,
//! with zero intermediate VNode tree. `view.Memo` wraps `rune::memo::memo_with_hash`,
//! `ui.virtualList` wraps `El::virtual_rows`, and frozen style objects (`Object.freeze`) are
//! decoded once per VM via [`Templates`].

pub(crate) mod atoms;
mod colors;
pub(crate) mod effects;
mod events;
#[cfg(test)]
mod handle_tests;

pub(crate) use colors::ColorCache;
pub(crate) use events::{Attach, Event, attach, run_event};
#[cfg(test)]
#[cfg(feature = "compiler")]
pub(crate) use colors::{COLOR_CACHE_CAP, MAX_COLOR_KEY_BYTES};
pub(crate) mod host;
pub(crate) mod jsx;
pub(crate) mod motion;
pub(crate) mod nodes;
pub(crate) mod props;
mod retained;
pub(crate) mod rich;
pub(crate) mod rows;
mod templates;
pub(crate) mod values;
pub(crate) mod view;

pub(crate) use templates::{Reuse, TEMPLATES_CAP, Templates};

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::bridge::{FnHandle, HostCtx, Val};
use rune::{Color, El};
use rune_core::fx::FxHashSet;

use crate::handle::PinGuard;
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
    pub(crate) surface: Rc<str>,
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

/// Reports a standard handler prop left unconsumed by a [`host::HostNode`]: hard error when
/// `strict_props` is enabled, one-time warning otherwise.
#[cold]
#[inline(never)]
pub(crate) fn unconsumed_handler(env: &Env, node: &str, name: &str) -> Result<(), String> {
    let message = format!("ui.{node}: unconsumed handler prop `{name}`");
    if env.strict_props {
        return Err(message);
    }
    env.warn_once(format!("{message} (ignored)"));
    Ok(())
}

/// One colour lookup observed while building a cached frozen template.
///
/// Distinguishes required colour props (`Env::resolve`, which warn and fall back to
/// `Color::TRANSPARENT` on missing tokens) from optional theme tokens (`Env::color`, such as
/// `"selected"`, `"separator"`, and `"text"`), so cache validation never warns or poisons
/// `ColorCache` with `Color::TRANSPARENT` when an optional token is absent from the palette.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RecordedColor {
    Resolved(Color),
    Optional(Option<Color>),
}

pub(crate) type Resolved = Vec<(Box<str>, RecordedColor)>;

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
    pub(crate) scroll_wrap: Option<crate::options::ScrollWrap>,
    pub(crate) text: rune::TextStyle,
    pub(crate) weights: [f32; 4],
    pub(crate) prefix: Rc<str>,
    pub(crate) surface: Rc<str>,
    pub(crate) list_seq: Cell<u32>,
    pub(crate) each_seq: Cell<u32>,
    pub(crate) scroll_seq: Cell<u32>,
    pub(crate) nodes: Rc<[host::HostNode]>,
    pub(crate) warned: Rc<RefCell<FxHashSet<String>>>,
    pub(crate) colors: Rc<RefCell<ColorCache>>,
    pub(crate) text_color: Cell<Option<Color>>,
    pub(crate) templates: Rc<RefCell<Templates>>,
    pub(crate) recording: RefCell<Option<Resolved>>,
}

/// One render's built elements, addressed by generation-tagged 47-bit inline token handles (bit 47 reserved for UI handles).
pub(crate) struct Arena {
    slots: Vec<Option<El>>,
    generation: u64,
    /// `(slot_index, scroll_to_id)` for elements owning a newly queued `scrollToIndex`.
    scroll_targets: Vec<(usize, u64)>,
}

/// A `virtualList` `scrollToIndex` mutation staged on a [`Frame`] until the render succeeds and
/// the owning node is placed in the returned element tree.
pub(crate) enum StagedScrollKind {
    Queue {
        id: u64,
        track_key: String,
        list_key: String,
        row_key: String,
        idx: usize,
        inline: bool,
    },
    Clear {
        track_key: String,
    },
}

pub(crate) struct StagedScrollOp {
    slot: usize,
    kind: StagedScrollKind,
}

/// Moves any staged scroll ops whose owning arena slot was just taken into `parent_slot`.
#[inline]
pub(crate) fn reparent_taken_scrolls(
    arena: &Arena,
    staged: &mut [StagedScrollOp],
    parent_slot: usize,
) {
    if staged.is_empty() {
        return;
    }
    for op in staged {
        if arena.is_taken(op.slot) {
            op.slot = parent_slot;
        }
    }
}

pub(crate) struct Frame {
    pub(crate) arena: Arena,
    pub(crate) attach: &'static Attach,
    pub(crate) env: Rc<Env>,
    /// Active enclosing memo key chain (`renderRow` / `view.Memo` / `ui.each`) joined by `\0`.
    pub(crate) memo_scope: Option<view::MemoKeyBuf>,
    /// `scrollToIndex` ops staged during this render; committed only for placed nodes on success.
    pub(crate) staged_scrolls: Vec<StagedScrollOp>,
}

rune_core::tls::thread_local! {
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
#[cfg(feature = "compiler")]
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
            arena: Arena {
                slots,
                generation,
                scroll_targets: Vec::new(),
            },
            attach,
            env,
            memo_scope: None,
            staged_scrolls: Vec::new(),
        })
    });
    let _pop = Pop;
    f()
}

pub(crate) fn with_memo_scope<R>(scope: &str, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<view::MemoKeyBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let prev = self.0.take();
            top(|frame| frame.memo_scope = prev);
        }
    }
    let prev = top(|frame| {
        let mut next = view::MemoKeyBuf::new();
        if let Some(parent) = frame.memo_scope.as_ref() {
            next.push_str(parent.as_str());
            next.push_str("\0");
        }
        next.push_str(scope);
        frame.memo_scope.replace(next)
    })
    .flatten();
    let _restore = Restore(prev);
    f()
}

pub(crate) fn rekey_memo_el(el: El, scroll_target: Option<u64>, new_key: &str) -> El {
    if let Some(id) = scroll_target {
        top(|f| f.rekey_staged_scroll(id, new_key));
    }
    el.key(new_key)
}

/// Drains staged `scrollToIndex` ops whose owning slot was placed into the returned frame root.
pub(crate) fn take_placed_scrolls() -> Vec<StagedScrollKind> {
    top(|frame| {
        if frame.staged_scrolls.is_empty() {
            return Vec::new();
        }
        let arena = &frame.arena;
        frame
            .staged_scrolls
            .drain(..)
            .filter(|op| arena.is_taken(op.slot))
            .map(|op| op.kind)
            .collect()
    })
    .unwrap_or_default()
}

pub(crate) fn top<R>(f: impl FnOnce(&mut Frame) -> R) -> Option<R> {
    FRAMES.with_borrow_mut(|frames| frames.last_mut().map(f))
}

impl Frame {
    pub(crate) fn put_with_scroll_op(
        &mut self,
        el: El,
        op: Option<StagedScrollKind>,
    ) -> Result<u64, String> {
        let slot = self.arena.alloc(el)?;
        if let Some(kind) = op {
            if let StagedScrollKind::Queue { id, .. } = kind {
                self.arena.scroll_targets.push((slot, id));
            }
            self.staged_scrolls.push(StagedScrollOp { slot, kind });
        }
        Ok(self.arena.handle(slot))
    }

    pub(crate) fn put_with_scroll_target(
        &mut self,
        el: El,
        scroll_target: Option<u64>,
    ) -> Result<u64, String> {
        let slot = match self.arena.alloc(el) {
            Ok(slot) => slot,
            Err(err) => {
                self.drop_taken_scrolls();
                return Err(err);
            }
        };
        reparent_taken_scrolls(&self.arena, &mut self.staged_scrolls, slot);
        if let Some(id) = scroll_target {
            self.arena.scroll_targets.push((slot, id));
        }
        Ok(self.arena.handle(slot))
    }

    pub(crate) fn drop_taken_scrolls(&mut self) {
        if self.staged_scrolls.is_empty() {
            return;
        }
        let arena = &self.arena;
        self.staged_scrolls.retain(|op| !arena.is_taken(op.slot));
    }

    fn rekey_staged_scroll(&mut self, id: u64, new_key: &str) {
        for op in &mut self.staged_scrolls {
            if let StagedScrollKind::Queue { id: op_id, list_key, .. } = &mut op.kind
                && *op_id == id
            {
                list_key.clear();
                list_key.push_str(new_key);
                return;
            }
        }
    }

    pub(crate) fn take(&mut self, handle: u64) -> Result<El, String> {
        self.arena.take(handle)
    }

    pub(crate) fn take_with_scroll_target(&mut self, handle: u64) -> Result<(El, Option<u64>), String> {
        let el = self.arena.take(handle)?;
        let slot = ((handle & SLOT_MASK) - 1) as usize;
        let scroll_target = self.arena.take_scroll_target(slot);
        Ok((el, scroll_target))
    }
}

impl Arena {
    #[inline]
    pub(crate) fn is_taken(&self, slot: usize) -> bool {
        self.slots.get(slot).is_some_and(Option::is_none)
    }

    pub(crate) fn take_scroll_target(&mut self, slot: usize) -> Option<u64> {
        if self.scroll_targets.is_empty() {
            return None;
        }
        let pos = self.scroll_targets.iter().position(|&(s, _)| s == slot)?;
        Some(self.scroll_targets.swap_remove(pos).1)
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
    #[inline]
    pub(crate) fn slot_index(handle: u64) -> Option<usize> {
        (handle & SLOT_MASK).checked_sub(1).map(|i| i as usize)
    }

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

/// `<name> is not a #rrggbb or #rrggbbaa colour`, built off [`Env::resolve`]'s cached path.
#[cold]
#[inline(never)]
fn bad_hex_err(name: &str) -> String {
    format!("{name} is not a #rrggbb or #rrggbbaa colour")
}

/// Extracts the 47-bit arena handle from an internal UI [`Val::Token`], ignoring host tokens.
#[inline]
pub(crate) const fn unwrap_handle(v: Val) -> Option<u64> {
    v.as_ui_handle()
}

impl Env {
    pub(crate) fn resolve(&self, name: &str) -> Result<Color, String> {
        if let Some(c) = self.cached(name) {
            self.note(name, RecordedColor::Resolved(c));
            return Ok(c);
        }
        let c = if name.starts_with('#') {
            rune::color::hex(name).ok_or_else(|| bad_hex_err(name))?
        } else if let Some(c) = (self.palette)(name, self.dark) {
            c
        } else {
            self.warn_once(format!("unknown colour {name}"));
            Color::TRANSPARENT
        };
        self.colors.borrow_mut().insert(name, self.render, c);
        self.note(name, RecordedColor::Resolved(c));
        Ok(c)
    }

    #[inline]
    fn note(&self, name: &str, c: RecordedColor) {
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
            self.note(name, RecordedColor::Optional(Some(c)));
            return Some(c);
        }
        let c = (self.palette)(name, self.dark);
        if let Some(c) = c {
            self.colors.borrow_mut().insert(name, self.render, c);
        }
        self.note(name, RecordedColor::Optional(c));
        c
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
        // A repeated warning (the common case on re-renders) costs one lookup, not a clone.
        let inserted = {
            let mut warned = self.warned.borrow_mut();
            !warned.contains(&message) && warned.insert(message.clone())
        };
        if inserted && let Some(script) = self.script.upgrade() {
            script.log(crate::LogLevel::Warn, &message);
        }
    }

    pub(crate) fn next_scroll_key(&self) -> String {
        let seq = self.scroll_seq.get();
        self.scroll_seq.set(seq.wrapping_add(1));
        format!("{}:scroll:{seq}", self.surface)
    }

    #[inline]
    pub(crate) fn wrap_scroll(&self, el: El, axes: (bool, bool)) -> El {
        match &self.scroll_wrap {
            Some(wrap) => wrap(el, axes, self.dark),
            None => el,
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
            surface: Rc::clone(&self.surface),
            script: self.script.clone(),
        }))
    }
}
