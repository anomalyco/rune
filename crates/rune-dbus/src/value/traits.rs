//! Iterative `Drop`, `Clone`, `PartialEq`, and `Debug` implementations for [`Value`] so deeply
//! nested values cannot overflow the call stack.

use std::fmt;
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::sync::Arc;

use super::Value;
use crate::names::Signature;

fn drain_children(value: &mut Value, stack: &mut Vec<Value>) {
    match value {
        Value::Array(_, items) | Value::Struct(items) => {
            if !items.is_empty() {
                stack.extend(core::mem::take(items));
            }
        }
        Value::Dict(_, _, entries) => {
            if !entries.is_empty() {
                for (k, v) in core::mem::take(entries) {
                    stack.push(k);
                    stack.push(v);
                }
            }
        }
        Value::Variant(inner) => {
            let child = core::mem::replace(inner.as_mut(), Value::U8(0));
            stack.push(child);
        }
        _ => {}
    }
}

impl Drop for Value {
    fn drop(&mut self) {
        let mut stack = Vec::new();
        drain_children(self, &mut stack);
        while let Some(mut next) = stack.pop() {
            drain_children(&mut next, &mut stack);
        }
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        let mut stack: Vec<(&Value, &Value)> = Vec::new();
        let mut pair = (self, other);
        loop {
            match pair {
                (Self::U8(a), Self::U8(b)) if a == b => {}
                (Self::Bool(a), Self::Bool(b)) if a == b => {}
                (Self::I16(a), Self::I16(b)) if a == b => {}
                (Self::U16(a), Self::U16(b)) if a == b => {}
                (Self::I32(a), Self::I32(b)) if a == b => {}
                (Self::U32(a), Self::U32(b)) if a == b => {}
                (Self::I64(a), Self::I64(b)) if a == b => {}
                (Self::U64(a), Self::U64(b)) if a == b => {}
                (Self::F64(a), Self::F64(b)) if a == b => {}
                (Self::Str(a), Self::Str(b)) if a == b => {}
                (Self::ObjectPath(a), Self::ObjectPath(b)) if a == b => {}
                (Self::Signature(a), Self::Signature(b)) if a == b => {}
                (Self::Bytes(a), Self::Bytes(b)) if a == b => {}
                (Self::Array(sa, a), Self::Array(sb, b)) if sa == sb && a.len() == b.len() => {
                    stack.extend(a.iter().zip(b.iter()).rev());
                }
                (Self::Struct(a), Self::Struct(b)) if a.len() == b.len() => {
                    stack.extend(a.iter().zip(b.iter()).rev());
                }
                (Self::Dict(ka, va, a), Self::Dict(kb, vb, b))
                    if ka == kb && va == vb && a.len() == b.len() =>
                {
                    for ((ak, av), (bk, bv)) in a.iter().zip(b.iter()).rev() {
                        stack.push((av, bv));
                        stack.push((ak, bk));
                    }
                }
                (Self::Variant(a), Self::Variant(b)) => {
                    pair = (a.as_ref(), b.as_ref());
                    continue;
                }
                #[cfg(unix)]
                (Self::Fd(a), Self::Fd(b)) if a.as_raw_fd() == b.as_raw_fd() => {}
                _ => return false,
            }
            let Some(next) = stack.pop() else {
                return true;
            };
            pair = next;
        }
    }
}

enum CloneFrame<'a> {
    Variant,
    Array {
        sig: Signature,
        iter: core::slice::Iter<'a, Value>,
        out: Vec<Value>,
    },
    Struct {
        iter: core::slice::Iter<'a, Value>,
        out: Vec<Value>,
    },
    DictKey {
        ksig: Signature,
        vsig: Signature,
        iter: core::slice::Iter<'a, (Value, Value)>,
        out: Vec<(Value, Value)>,
        val_src: &'a Value,
    },
    DictVal {
        ksig: Signature,
        vsig: Signature,
        iter: core::slice::Iter<'a, (Value, Value)>,
        out: Vec<(Value, Value)>,
        key: Value,
    },
}

impl Clone for Value {
    fn clone(&self) -> Self {
        let mut stack: Vec<CloneFrame<'_>> = Vec::new();
        let mut cur = self;
        loop {
            let mut produced = match cur {
                Self::U8(v) => Self::U8(*v),
                Self::Bool(v) => Self::Bool(*v),
                Self::I16(v) => Self::I16(*v),
                Self::U16(v) => Self::U16(*v),
                Self::I32(v) => Self::I32(*v),
                Self::U32(v) => Self::U32(*v),
                Self::I64(v) => Self::I64(*v),
                Self::U64(v) => Self::U64(*v),
                Self::F64(v) => Self::F64(*v),
                Self::Str(v) => Self::Str(v.clone()),
                Self::ObjectPath(v) => Self::ObjectPath(v.clone()),
                Self::Signature(v) => Self::Signature(v.clone()),
                Self::Bytes(v) => Self::Bytes(v.clone()),
                #[cfg(unix)]
                Self::Fd(v) => Self::Fd(Arc::clone(v)),
                Self::Variant(inner) => {
                    stack.push(CloneFrame::Variant);
                    cur = inner.as_ref();
                    continue;
                }
                Self::Array(sig, items) => {
                    let mut iter = items.iter();
                    if let Some(first) = iter.next() {
                        stack.push(CloneFrame::Array {
                            sig: sig.clone(),
                            iter,
                            out: Vec::with_capacity(items.len()),
                        });
                        cur = first;
                        continue;
                    }
                    Self::Array(sig.clone(), Vec::new())
                }
                Self::Struct(items) => {
                    let mut iter = items.iter();
                    if let Some(first) = iter.next() {
                        stack.push(CloneFrame::Struct {
                            iter,
                            out: Vec::with_capacity(items.len()),
                        });
                        cur = first;
                        continue;
                    }
                    Self::Struct(Vec::new())
                }
                Self::Dict(ksig, vsig, entries) => {
                    let mut iter = entries.iter();
                    if let Some((k, v)) = iter.next() {
                        stack.push(CloneFrame::DictKey {
                            ksig: ksig.clone(),
                            vsig: vsig.clone(),
                            iter,
                            out: Vec::with_capacity(entries.len()),
                            val_src: v,
                        });
                        cur = k;
                        continue;
                    }
                    Self::Dict(ksig.clone(), vsig.clone(), Vec::new())
                }
            };

            loop {
                let Some(frame) = stack.pop() else {
                    return produced;
                };
                match frame {
                    CloneFrame::Variant => produced = Self::Variant(Box::new(produced)),
                    CloneFrame::Array { sig, mut iter, mut out } => {
                        out.push(produced);
                        if let Some(next) = iter.next() {
                            stack.push(CloneFrame::Array { sig, iter, out });
                            cur = next;
                            break;
                        }
                        produced = Self::Array(sig, out);
                    }
                    CloneFrame::Struct { mut iter, mut out } => {
                        out.push(produced);
                        if let Some(next) = iter.next() {
                            stack.push(CloneFrame::Struct { iter, out });
                            cur = next;
                            break;
                        }
                        produced = Self::Struct(out);
                    }
                    CloneFrame::DictKey { ksig, vsig, iter, out, val_src } => {
                        stack.push(CloneFrame::DictVal { ksig, vsig, iter, out, key: produced });
                        cur = val_src;
                        break;
                    }
                    CloneFrame::DictVal { ksig, vsig, mut iter, mut out, key } => {
                        out.push((key, produced));
                        if let Some((nk, nv)) = iter.next() {
                            stack.push(CloneFrame::DictKey { ksig, vsig, iter, out, val_src: nv });
                            cur = nk;
                            break;
                        }
                        produced = Self::Dict(ksig, vsig, out);
                    }
                }
            }
        }
    }
}

enum DebugItem<'a> {
    Val(&'a Value),
    Lit(&'static str),
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut stack = vec![DebugItem::Val(self)];
        while let Some(item) = stack.pop() {
            let val = match item {
                DebugItem::Lit(s) => {
                    f.write_str(s)?;
                    continue;
                }
                DebugItem::Val(v) => v,
            };
            match val {
                Self::U8(v) => write!(f, "U8({v:?})")?,
                Self::Bool(v) => write!(f, "Bool({v:?})")?,
                Self::I16(v) => write!(f, "I16({v:?})")?,
                Self::U16(v) => write!(f, "U16({v:?})")?,
                Self::I32(v) => write!(f, "I32({v:?})")?,
                Self::U32(v) => write!(f, "U32({v:?})")?,
                Self::I64(v) => write!(f, "I64({v:?})")?,
                Self::U64(v) => write!(f, "U64({v:?})")?,
                Self::F64(v) => write!(f, "F64({v:?})")?,
                Self::Str(v) => write!(f, "Str({v:?})")?,
                Self::ObjectPath(v) => write!(f, "ObjectPath({v:?})")?,
                Self::Signature(v) => write!(f, "Signature({v:?})")?,
                Self::Bytes(v) => write!(f, "Bytes({v:?})")?,
                #[cfg(unix)]
                Self::Fd(v) => write!(f, "Fd({v:?})")?,
                Self::Variant(inner) => {
                    f.write_str("Variant(")?;
                    stack.push(DebugItem::Lit(")"));
                    stack.push(DebugItem::Val(inner.as_ref()));
                }
                Self::Array(sig, items) => {
                    write!(f, "Array({sig:?}, [")?;
                    stack.push(DebugItem::Lit("])"));
                    for (idx, elem) in items.iter().enumerate().rev() {
                        stack.push(DebugItem::Val(elem));
                        if idx > 0 {
                            stack.push(DebugItem::Lit(", "));
                        }
                    }
                }
                Self::Struct(items) => {
                    f.write_str("Struct([")?;
                    stack.push(DebugItem::Lit("])"));
                    for (idx, elem) in items.iter().enumerate().rev() {
                        stack.push(DebugItem::Val(elem));
                        if idx > 0 {
                            stack.push(DebugItem::Lit(", "));
                        }
                    }
                }
                Self::Dict(ksig, vsig, entries) => {
                    write!(f, "Dict({ksig:?}, {vsig:?}, [")?;
                    stack.push(DebugItem::Lit("])"));
                    for (idx, (k, v)) in entries.iter().enumerate().rev() {
                        stack.push(DebugItem::Lit(")"));
                        stack.push(DebugItem::Val(v));
                        stack.push(DebugItem::Lit(", "));
                        stack.push(DebugItem::Val(k));
                        stack.push(DebugItem::Lit("("));
                        if idx > 0 {
                            stack.push(DebugItem::Lit(", "));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
