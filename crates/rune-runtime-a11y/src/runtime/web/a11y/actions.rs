//! Web accessibility mirror action dispatch and custom action button emission.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use super::{A11yItem, RuntimeCore};
#[allow(unused_imports)]
use crate::runtime::web::ext::*;
#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
use crate::runtime::Action;

#[allow(dead_code)]
#[doc(hidden)]
pub trait WebA11yActionsCoreExt {
    fn push_web_custom_actions(
        &self,
        i: usize,
        rect: [f32; 4],
        host: Option<usize>,
        dir: Option<&'static str>,
        lang: Option<Option<crate::text::Language>>,
        push: impl FnMut(A11yItem),
    );
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    fn web_a11y_action(&mut self, event: &rune_json::Value) -> bool;
}

impl WebA11yActionsCoreExt for RuntimeCore {
    /// Appends hidden custom-action mirror buttons for node `i` under `host` when enabled and allowed.
    fn push_web_custom_actions(
        &self,
        i: usize,
        rect: [f32; 4],
        host: Option<usize>,
        dir: Option<&'static str>,
        lang: Option<Option<crate::text::Language>>,
        mut push: impl FnMut(A11yItem),
    ) {
        if self.node_disabled(i) || !self.allowed(i) {
            return;
        }
        let n = self.tree.node(i);
        let Some(actions) = n.handlers.get().and_then(|h| h.custom_a11y_actions.as_deref()) else {
            return;
        };
        for a in actions {
            let mut item = A11yItem::new("button", &n.path, [rect[0], rect[1], 1.0, 1.0]);
            item.text = a.label.clone();
            item.custom_action = Some(a.id.clone());
            item.parent = host;
            item.dir = dir;
            item.lang = lang;
            push(item);
        }
    }

    /// Dispatches assistive-tech activation of a mirrored button, inline link, or custom action.
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    fn web_a11y_action(&mut self, event: &rune_json::Value) -> bool {
        let Some(path) = event["path"].as_str() else { return false };
        match event["kind"].as_str() {
            Some("a11y_press") => {
                let Some(i) = self.live(path) else { return false };
                if !self.allowed(i) { return false; }
                if self.tree.node(i).a11y.more.as_deref().is_some_and(|m| m.proxy.actions.is_some()) {
                    return !self.node_disabled(i) && self.queue_a11y_delegate(i, crate::a11y::Action::Click);
                }
                if self.tree.node(i).handlers.on_press.is_some() {
                    if self.node_press_disabled(i) { return false; }
                    self.frame.queue.push(Action::Press(path.to_owned(), crate::PointerButton::Primary, false, None, 0));
                    true
                } else if self.node_disabled(i) {
                    false
                } else if self.tree.node(i).input.is_some() && !self.tree.node(i).is_delegated_text_provider() {
                    self.queue_a11y(path.to_owned(), crate::a11y::actions::A11yAct::Focus(None));
                    true
                } else {
                    self.queue_a11y_delegate(i, crate::a11y::Action::Click)
                }
            }
            Some("a11y_link") => {
                let Some(k) = event["link"].as_u64().and_then(|n| usize::try_from(n).ok()) else { return false };
                let Some(i) = self.live(path) else { return false };
                if self.node_disabled(i) || !self.allowed(i) || self.tree.node(i).text().is_none_or(|t| k >= t.cold.links.len()) { return false; }
                self.frame.queue.push(Action::Link(path.to_owned(), k, crate::PointerButton::Primary, false, None, 0));
                true
            }
            Some("a11y_custom") => {
                let Some(id) = event["id"].as_str() else { return false };
                let Some(i) = self.live(path) else { return false };
                if self.node_disabled(i) || !self.allowed(i) { return false; }
                let has = self.tree.node(i)
                    .handlers
                    .get()
                    .and_then(|h| h.custom_a11y_actions.as_deref())
                    .is_some_and(|list| list.iter().any(|a| a.id == id));
                if !has { return false; }
                self.queue_a11y(path.to_owned(), crate::a11y::actions::A11yAct::CustomAction(id.to_owned()));
                true
            }
            Some("a11y_value") => {
                let Some(text) = event["text"].as_str() else { return false };
                let Some(i) = self.live(path) else { return false };
                if self.node_disabled(i) || !self.allowed(i) || self.is_node_read_only(i) { return false; }
                if self.tree.node(i).input.as_deref().is_some_and(|inp| inp.access.is_some()) {
                    self.queue_a11y(path.to_owned(), crate::a11y::actions::A11yAct::SetValue(rune_core::zeroize::Zeroizing::new(text.to_owned())));
                    true
                } else {
                    crate::a11y::actions::queue_delegate_text_value(&mut self.semantic_host(), i, text)
                }
            }
            _ => false,
        }
    }
}
