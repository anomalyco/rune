//! UI event plumbing: the type-erased [`Attach`] table that wires `El` callbacks to script
//! handlers, and the [`Event`] payload handed to JS.

use std::rc::{Rc, Weak};

use rune::{El, Tx};

use super::{Callback, rows};
use crate::bridge::{HostCtx, Val};
use crate::handle::Record;
use crate::script::Inner;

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
    el.set_on_press(move |s: &mut S, tx: &mut rune::Tx| {
        run_event(s, tx, &cb, "press", key.clone(), fields.clone());
    });
}

pub(crate) fn run_event<S: 'static>(
    s: &mut S,
    tx: &mut rune::Tx,
    cb: &Rc<Callback>,
    kind: &'static str,
    key: Option<Rc<str>>,
    fields: Fields,
) {
    if let Some(script) = cb.script.upgrade() {
        let mods = tx.mods();
        let event = Event {
            kind,
            fields,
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
