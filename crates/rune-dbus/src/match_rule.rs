//! D-Bus signal match rule builder, wire rule serializer, and client-side message matcher.

use std::fmt::Write as _;

use crate::message::{Message, MessageType};

/// D-Bus `AddMatch` / `RemoveMatch` rule builder and client-side filter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MatchRule {
    pub msg_type: Option<MessageType>,
    pub sender: Option<String>,
    pub interface: Option<String>,
    pub member: Option<String>,
    pub path: Option<String>,
    pub path_namespace: Option<String>,
    pub destination: Option<String>,
    pub arg0namespace: Option<String>,
    pub args: Vec<(u8, String)>,
}

impl MatchRule {
    /// Creates a rule matching `type='signal'`.
    pub fn signal() -> Self {
        Self { msg_type: Some(MessageType::Signal), ..Self::default() }
    }

    pub fn sender(mut self, sender: impl Into<String>) -> Self {
        self.sender = Some(sender.into());
        self
    }

    pub fn interface(mut self, interface: impl Into<String>) -> Self {
        self.interface = Some(interface.into());
        self
    }

    pub fn member(mut self, member: impl Into<String>) -> Self {
        self.member = Some(member.into());
        self
    }

    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    pub fn path_namespace(mut self, ns: impl Into<String>) -> Self {
        self.path_namespace = Some(ns.into());
        self
    }

    pub fn destination(mut self, dest: impl Into<String>) -> Self {
        self.destination = Some(dest.into());
        self
    }

    pub fn arg0namespace(mut self, ns: impl Into<String>) -> Self {
        self.arg0namespace = Some(ns.into());
        self
    }

    pub fn arg(mut self, index: u8, value: impl Into<String>) -> Self {
        self.args.push((index, value.into()));
        self
    }

    /// Formats this rule into the comma-separated `key='value'` string expected by `AddMatch`.
    pub fn to_rule_string(&self) -> String {
        let mut out = String::new();
        if let Some(ty) = self.msg_type {
            let label = match ty {
                MessageType::MethodCall => "method_call",
                MessageType::MethodReturn => "method_return",
                MessageType::Error => "error",
                MessageType::Signal => "signal",
            };
            push_kv(&mut out, "type", label);
        }
        if let Some(v) = &self.sender { push_kv(&mut out, "sender", v); }
        if let Some(v) = &self.interface { push_kv(&mut out, "interface", v); }
        if let Some(v) = &self.member { push_kv(&mut out, "member", v); }
        if let Some(v) = &self.path { push_kv(&mut out, "path", v); }
        if let Some(v) = &self.path_namespace { push_kv(&mut out, "path_namespace", v); }
        if let Some(v) = &self.destination { push_kv(&mut out, "destination", v); }
        if let Some(v) = &self.arg0namespace { push_kv(&mut out, "arg0namespace", v); }
        for (idx, val) in &self.args {
            if !out.is_empty() {
                out.push(',');
            }
            write!(out, "arg{idx}=").ok();
            push_quoted(&mut out, val);
        }
        out
    }

    /// Returns `true` if `msg` matches all fields configured on this rule, requiring an exact
    /// `sender` match (use [`Self::matches_with_owner`] when matching a well-known sender against
    /// its bus-resolved unique owner name).
    pub fn matches(&self, msg: &Message) -> bool {
        self.matches_with_owner(msg, None)
    }

    /// Returns `true` if `msg` matches all fields configured on this rule.
    ///
    /// When `self.sender` is a unique name (`:…`), exact equality is enforced. When it is a
    /// well-known name (e.g. `"org.a11y.Bus"`), `msg.header.sender` must equal either the
    /// well-known name itself or `resolved_owner` (the unique owner tracked via `GetNameOwner` /
    /// `NameOwnerChanged`), preventing unrelated `:…` peers from spoofing signals across multiple
    /// subscriptions on the same connection.
    pub fn matches_with_owner(&self, msg: &Message, resolved_owner: Option<&str>) -> bool {
        if let Some(ty) = self.msg_type && msg.header.msg_type != ty {
            return false;
        }
        if let Some(rule_sender) = &self.sender {
            let Some(msg_sender) = msg.header.sender.as_deref() else {
                return false;
            };
            if rule_sender.starts_with(':') {
                if msg_sender != rule_sender {
                    return false;
                }
            } else if msg_sender != rule_sender && resolved_owner != Some(msg_sender) {
                return false;
            }
        }
        if let Some(v) = &self.interface && msg.header.interface.as_deref() != Some(v.as_str()) {
            return false;
        }
        if let Some(v) = &self.member && msg.header.member.as_deref() != Some(v.as_str()) {
            return false;
        }
        if let Some(v) = &self.path && msg.header.path.as_deref() != Some(v.as_str()) {
            return false;
        }
        if let Some(ns) = &self.path_namespace {
            let Some(p) = msg.header.path.as_deref() else {
                return false;
            };
            if !path_in_namespace(p, ns) {
                return false;
            }
        }
        if let Some(v) = &self.destination && msg.header.destination.as_deref() != Some(v.as_str()) {
            return false;
        }
        if self.arg0namespace.is_some() || !self.args.is_empty() {
            let max_idx = self
                .args
                .iter()
                .map(|(i, _)| *i as usize)
                .max()
                .unwrap_or(0);
            let Some(decoded_args) = decode_leading_args(msg, max_idx + 1) else {
                return false;
            };
            if let Some(ns) = &self.arg0namespace {
                let Some(Some(arg0)) = decoded_args.first() else {
                    return false;
                };
                if !name_in_namespace(arg0, ns) {
                    return false;
                }
            }
            for (idx, expected) in &self.args {
                let Some(Some(actual)) = decoded_args.get(*idx as usize) else {
                    return false;
                };
                if actual != expected {
                    return false;
                }
            }
        }
        true
    }
}

fn push_kv(out: &mut String, key: &str, val: &str) {
    if !out.is_empty() {
        out.push(',');
    }
    out.push_str(key);
    out.push('=');
    push_quoted(out, val);
}

fn push_quoted(out: &mut String, val: &str) {
    out.push('\'');
    for ch in val.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
}

fn path_in_namespace(path: &str, ns: &str) -> bool {
    if path == ns {
        return true;
    }
    if ns == "/" {
        return path.starts_with('/');
    }
    path.starts_with(ns) && path.as_bytes().get(ns.len()) == Some(&b'/')
}

fn name_in_namespace(name: &str, ns: &str) -> bool {
    name == ns || (name.starts_with(ns) && name.as_bytes().get(ns.len()) == Some(&b'.'))
}

fn decode_leading_args(msg: &Message, count: usize) -> Option<Vec<Option<String>>> {
    let mut dec = msg.decoder();
    let mut out = Vec::with_capacity(count);
    for ty in msg.header.signature.complete_types().take(count) {
        let mut val = dec.decode_value_with_sig(ty).ok()?;
        let as_str = match &mut val {
            crate::Value::Str(s) => Some(core::mem::take(s)),
            crate::Value::ObjectPath(p) => {
                Some(core::mem::replace(p, crate::names::ObjectPath::from_static("/")).into_inner())
            }
            _ => None,
        };
        out.push(as_str);
    }
    Some(out)
}