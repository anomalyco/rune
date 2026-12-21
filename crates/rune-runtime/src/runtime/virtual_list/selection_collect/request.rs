//! Programmatic selection requests (`Tx::select_text`, `select_all_text`, clear), including
//! requests that name text in unbuilt virtual rows.
use super::super::{MAX_VIRTUAL_COPY_ROWS, OffscreenText};
use crate::el::SelectRequest;
use crate::runtime::selectable::floor_boundary;
use crate::runtime::selectable::phase::{self, Selection};
use crate::runtime::{RuntimeCore, ViewDriver};

impl RuntimeCore {
    /// Carries out a `Tx::select_text`, `select_all_text` or `clear_text_selection`.
    #[doc(hidden)] pub fn select_request(&mut self, app: &dyn ViewDriver, request: SelectRequest) {
        let named = |key: &str| self.tree.walk_present().find(|&i| self.tree.node(i).named(key) && !self.subtree_exiting(i) && self.allowed(i));
        match request {
            SelectRequest::Clear => self.clear_text_selection(),
            SelectRequest::Range(key, range) => {
                let Some(i) = named(&key).filter(|&i| self.is_selectable(i)) else {
                    self.select_unmounted_request(app, &SelectRequest::Range(key, range));
                    return;
                };
                let content = self.content_of(i).to_owned();
                let (a, b) = (floor_boundary(&content, range.start), floor_boundary(&content, range.end.max(range.start)));
                let path = self.tree.node(i).path.clone();
                self.select_step(phase::Event::Select(Selection::new(path.to_string(), content, (a, b), (a, b))));
            }
            SelectRequest::All(key) => {
                let Some(i) = named(&key) else {
                    self.select_unmounted_request(app, &SelectRequest::All(key));
                    return;
                };
                if let Some((first, last)) = self.virtual_span_under(app, i) {
                    self.select_span_ends(first, last);
                    return;
                }
                if self.tree.node(i).selection_group() {
                    let members = self.group_texts(i);
                    if let (Some(&first), Some(&last)) = (members.first(), members.last()) {
                        self.select_span(first, last);
                        return;
                    }
                }
                let texts = || self.tree.walk_preorder(i)
                    .filter(|&j| self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j));
                let Some(first) = texts().next() else { return };
                let last = match self.group_of(first) {
                    Some(g) => texts().filter(|&j| self.group_of(j) == Some(g)).last().unwrap_or(first),
                    None => first,
                };
                self.select_span(first, last);
            }
        }
    }

    /// `select_request`, recording what an `El::on_selection_change` callback changed as already
    /// heard so it doesn't fire again on its own request.
    #[doc(hidden)] pub fn apply_select_request_impl(&mut self, app: &dyn ViewDriver, request: SelectRequest, from_change: bool) {
        if !matches!(request, SelectRequest::Clear) {
            self.materialize_all_eager_scroll_culls();
            self.ensure_all_released_text_layouts();
        }
        self.select_request(app, request);
        if from_change {
            let _ = self.selection_changes(app);
        }
    }

    /// Handles `Tx::select_text` / `Tx::select_all_text` when `selector` names an element in an
    /// unbuilt virtual row.
    #[doc(hidden)] pub fn select_unmounted_request(&mut self, app: &dyn ViewDriver, request: &SelectRequest) -> bool {
        let selector = match request {
            SelectRequest::Clear => return false,
            SelectRequest::Range(k, _) | SelectRequest::All(k) => k.as_str(),
        };
        let lists: Vec<String> = self.commit.virtuals.keys()
            .filter(|lp| self.virtual_list_allowed(lp))
            .cloned()
            .collect();

        for list_path in lists {
            if self
                .commit
                .virtuals
                .get(&list_path)
                .is_some_and(|v| v.has_unhydrated_prefix())
            {
                self.hydrate_virtual_prefix_to(app, &list_path, usize::MAX);
            }
            let Some(v) = self.commit.virtuals.get(&list_path) else { continue };
            let count = v.keys.len();
            let mut candidate_rows: Vec<usize> = (0..count)
                .filter(|&r| !v.is_mounted(r))
                .filter(|&r| {
                    let rk = &v.keys[r];
                    selector == rk
                        || selector.strip_prefix(rk.as_str()).is_some_and(|s| s.starts_with('/'))
                        || selector.rsplit('/').any(|seg| seg == rk)
                })
                .collect();
            if candidate_rows.is_empty() {
                candidate_rows.extend((0..count).filter(|&r| !v.is_mounted(r)).take(MAX_VIRTUAL_COPY_ROWS));
            }
            for r in candidate_rows {
                let (mut texts, mut providers) = (Vec::new(), Vec::new());
                self.build_unmounted_row(app, &list_path, r, &mut texts, &mut providers);
                match request {
                    SelectRequest::Range(_, byte_range) => {
                        if let Some(t) = texts.iter().find(|t| t.path == selector || crate::flight::selects(selector, &t.path, t.key.as_deref())) {
                            let target_path = t.path.clone();
                            let content = t.spec.content_str().to_owned();
                            let (a, b) = (
                                floor_boundary(&content, byte_range.start),
                                floor_boundary(&content, byte_range.end.max(byte_range.start)),
                            );
                            self.pin_offscreen_row(app, &list_path, r);
                            let Some(end_ref) = self.resolve_end(&target_path, None) else { return false };
                            let mut sel = Selection::new(target_path, content, (a, b), (a, b));
                            sel.anchor_end = self.virtual_end_of(end_ref, a);
                            self.select_step(phase::Event::Select(sel));
                            return true;
                        }
                    }
                    SelectRequest::All(_) => {
                        let row_path = crate::runtime::flatten::node_path(&list_path, Some(&self.commit.virtuals[&list_path].keys[r]), 0);
                        let row_key = &self.commit.virtuals[&list_path].keys[r];
                        let row_matches = row_path == selector || crate::flight::selects(selector, &row_path, Some(row_key));
                        let matching: Vec<&OffscreenText> = if row_matches {
                            texts.iter().collect()
                        } else {
                            texts.iter().filter(|t| t.path == selector || crate::flight::selects(selector, &t.path, t.key.as_deref())).collect()
                        };
                        if let Some(&first_t) = matching.first() {
                            let gp = first_t.group_path.as_deref();
                            let last_t = match gp {
                                Some(g) => matching.iter().copied().rfind(|t| t.group_path.as_deref() == Some(g)).unwrap_or(first_t),
                                None => first_t,
                            };
                            let (p0, p1) = (first_t.path.clone(), last_t.path.clone());
                            self.pin_offscreen_row(app, &list_path, r);
                            let (Some(e0), Some(e1)) = (self.resolve_end(&p0, None), self.resolve_end(&p1, None)) else { return false };
                            self.select_span_ends(e0, e1);
                            return true;
                        }
                    }
                    SelectRequest::Clear => {}
                }
            }
        }
        false
    }
}
