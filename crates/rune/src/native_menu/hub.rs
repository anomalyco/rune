//! Shared menu-snapshot storage, validation, lookup, and typed action dispatch.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::app::Shared;
use crate::machine::{Attempt, Seq};
use crate::AppHandle;

use super::{
    Description, EntryKind, Location, MenuAction, MenuError, MenuItem, NATIVE_SUPPORTED,
};

/// Whether an App's window is running, and whether it runs with no native menu bar.
pub(super) enum Presence {
    /// No window of the App runs: `set_menu` says NotRunning and a click goes nowhere.
    Absent,
    /// A window runs. Headless runs the menu actions on the state thread with no bar.
    Running { headless: bool },
}

impl Presence {
    pub(super) fn running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    pub(super) fn headless(&self) -> bool {
        matches!(self, Self::Running { headless: true })
    }
}

pub(super) struct CoreState {
    pub(super) descriptions: Vec<Description>,
    /// Opt-in leftmost app-menu title for non-macOS/iOS menu bars (`App::app_menu_title` /
    /// `AppHandle::set_app_menu_title`), normalized so empty/whitespace is stored as `None`.
    pub(super) app_menu_title: Option<String>,
    /// Incremented whenever `descriptions` is cleared without holding the typed actions lock, so
    /// the typed table discards stale actions before its next read or write.
    clear_gen: u64,
    /// Each new set of items is a new attempt: a click on an item from an earlier set, or a
    /// guard that drained one, is stale. It is the version of `descriptions`, so it outlives a run.
    pub(super) revision: Seq,
    pub(super) presence: Presence,
    pub(super) errors: Vec<MenuError>,
    dispatch: Option<Dispatch>,
    #[cfg(any(feature = "devtools", test))]
    stateless_actions: rune_core::fx::FxHashMap<String, crate::app::shell_hooks::StatelessMenuFire>,
}

impl CoreState {
    pub(super) fn clear(&mut self) {
        self.descriptions.clear();
        #[cfg(any(feature = "devtools", test))]
        self.stateless_actions.clear();
        self.clear_gen += 1;
    }

    fn check_set(&self, descriptions: &[Description]) -> Result<(), MenuError> {
        if !NATIVE_SUPPORTED && !self.presence.headless() {
            return Err(MenuError::Unsupported);
        }
        if !self.presence.running() {
            return Err(MenuError::NotRunning);
        }
        validate(descriptions)
    }
}

pub(super) struct HubCore {
    pub(super) state: Mutex<CoreState>,
    pub(super) app_menu_title_gen: AtomicU64,
}

impl Default for HubCore {
    fn default() -> Self {
        Self {
            state: Mutex::new(CoreState {
                descriptions: Vec::new(),
                app_menu_title: None,
                clear_gen: 0,
                revision: Seq::default(),
                presence: Presence::Absent,
                errors: Vec::new(),
                dispatch: None,
                #[cfg(any(feature = "devtools", test))]
                stateless_actions: rune_core::fx::FxHashMap::default(),
            }),
            app_menu_title_gen: AtomicU64::new(0),
        }
    }
}

impl HubCore {
    pub(super) fn take_errors(&self) -> Vec<MenuError> {
        std::mem::take(&mut crate::sync::lock_unpoisoned(&self.state).errors)
    }

    pub(crate) fn set_app_menu_title(&self, title: Option<String>) -> bool {
        let next = super::normalize_app_menu_title(title.as_deref()).map(str::to_owned);
        let mut state = crate::sync::lock_unpoisoned(&self.state);
        if state.app_menu_title == next {
            return false;
        }
        state.app_menu_title = next;
        state.revision.next();
        self.app_menu_title_gen.fetch_add(1, Ordering::Release);
        true
    }

    pub(crate) fn sync_app_menu_title(&self, runtime_core: &mut crate::runtime::RuntimeCore) -> bool {
        if self.app_menu_title_gen.load(Ordering::Acquire) == 0
            && runtime_core.app_menu_title().is_none()
        {
            return false;
        }
        let title = crate::sync::lock_unpoisoned(&self.state).app_menu_title.clone();
        let before = runtime_core.needs_commit();
        runtime_core.set_app_menu_title(title.as_deref());
        !before && runtime_core.needs_commit()
    }
}

pub(crate) struct Hub<S> {
    pub(super) core: Arc<HubCore>,
    pub(super) actions: Mutex<(u64, Vec<MenuAction<S>>)>,
}

impl HubCore {
    #[cfg(any(feature = "devtools", test))]
    pub(super) fn push_stateless(
        &self,
        description: Description,
        fire: crate::app::shell_hooks::StatelessMenuFire,
    ) {
        let prev = {
            let mut state = crate::sync::lock_unpoisoned(&self.state);
            let id = description.meta.id.clone();
            state.descriptions.push(description);
            let prev = state.stateless_actions.insert(id, fire);
            state.revision.next();
            prev
        };
        drop(prev);
    }
}

pub(crate) trait MenusHubExt<S> {
    fn hub(&self) -> &Hub<S>;
}

impl<S: 'static> MenusHubExt<S> for crate::app::shell_hooks::MenusHub<S> {
    fn hub(&self) -> &Hub<S> {
        self.get_or_init_hub(
            || Arc::new(HubCore::default()),
            |core| Hub {
                core: Arc::clone(core)
                    .downcast::<HubCore>()
                    .expect("MenusHub core must be native_menu::hub::HubCore"),
                actions: Mutex::new((0, Vec::new())),
            },
        )
    }
}

impl<S: 'static> Hub<S> {

    fn make_dispatch(shared: &Arc<Shared<S>>) -> Dispatch {
        let weak = Arc::downgrade(shared);
        Arc::new(move |revision, id| {
            if let Some(shared) = weak.upgrade() {
                dispatch_typed(&shared, revision, id);
            }
        })
    }

    pub(super) fn push(&self, shared: &Arc<Shared<S>>, item: MenuItem<S>) {
        let mut new_actions = Vec::new();
        let description = item.split(&mut new_actions);
        let dropped_actions = {
            let mut state = crate::sync::lock_unpoisoned(&self.core.state);
            if state.dispatch.is_none() {
                state.dispatch = Some(Self::make_dispatch(shared));
            }
            let mut actions = crate::sync::lock_unpoisoned(&self.actions);
            let cleared = if actions.0 != state.clear_gen {
                actions.0 = state.clear_gen;
                std::mem::take(&mut actions.1)
            } else {
                Vec::new()
            };
            state.descriptions.push(description);
            actions.1.extend(new_actions);
            state.revision.next();
            cleared
        };
        drop(dropped_actions);
    }

    pub(super) fn set(
        &self,
        shared: &Arc<Shared<S>>,
        descriptions: Vec<Description>,
        new_actions: Vec<MenuAction<S>>,
    ) -> Result<(), MenuError> {
        let old = {
            let mut state = crate::sync::lock_unpoisoned(&self.core.state);
            state.check_set(&descriptions)?;
            if state.dispatch.is_none() {
                state.dispatch = Some(Self::make_dispatch(shared));
            }
            let mut actions = crate::sync::lock_unpoisoned(&self.actions);
            let old_descriptions = std::mem::replace(&mut state.descriptions, descriptions);
            let old_actions = std::mem::replace(&mut *actions, (state.clear_gen, new_actions)).1;
            #[cfg(any(feature = "devtools", test))]
            let old_stateless = std::mem::take(&mut state.stateless_actions);
            #[cfg(not(any(feature = "devtools", test)))]
            let old_stateless = ();
            state.revision.next();
            (old_descriptions, old_actions, old_stateless)
        };
        drop(old);
        Ok(())
    }
}

impl<S> Hub<S> {
    fn resolve_action(&self, revision: Attempt, id: &str) -> Option<MenuAction<S>> {
        let state = crate::sync::lock_unpoisoned(&self.core.state);
        if !state.presence.running() || state.revision.current() != revision {
            return None;
        }
        let (index, _) = lookup(&state, id).ok()?;
        let actions = crate::sync::lock_unpoisoned(&self.actions);
        (actions.0 == state.clear_gen).then(|| actions.1.get(index).cloned()).flatten()
    }
}

pub(super) fn validate(descriptions: &[Description]) -> Result<(), MenuError> {
    // App-defined menu item ids (trusted internal keys): Fx hashing, membership only.
    let mut ids =
        rune_core::fx::FxHashSet::with_capacity_and_hasher(descriptions.len(), Default::default());
    let mut has_about = false;
    validate_entries(descriptions, false, &mut ids, &mut has_about)
}

fn validate_entries<'a>(
    descriptions: &'a [Description],
    nested: bool,
    ids: &mut rune_core::fx::FxHashSet<&'a str>,
    has_about: &mut bool,
) -> Result<(), MenuError> {
    for d in descriptions {
        if nested {
            if d.meta.location != Location::App {
                return Err(MenuError::Invalid("submenu item cannot set menu or dock".into()));
            }
            if d.meta.replaces_about {
                return Err(MenuError::Invalid("about item must be in the app menu".into()));
            }
        } else {
            if matches!(&d.meta.location, Location::Named(title) if title.trim().is_empty()) {
                return Err(MenuError::Invalid("empty menu title".into()));
            }
            if d.meta.replaces_about {
                if d.meta.location != Location::App {
                    return Err(MenuError::Invalid("about item must be in the app menu".into()));
                }
                if d.meta.after.is_some() {
                    return Err(MenuError::Invalid("about item cannot use after".into()));
                }
                if d.meta.alternate {
                    return Err(MenuError::Invalid("about item cannot be an alternate".into()));
                }
                if *has_about {
                    return Err(MenuError::Invalid("duplicate about item".into()));
                }
                *has_about = true;
            }
        }
        match &d.kind {
            EntryKind::Separator => {}
            EntryKind::Action => {
                if d.meta.id.trim().is_empty() || d.meta.title.trim().is_empty() {
                    return Err(MenuError::Invalid("empty id or title".into()));
                }
                if !ids.insert(d.meta.id.as_str()) {
                    return Err(MenuError::Invalid(format!("duplicate id {}", d.meta.id)));
                }
            }
            EntryKind::Submenu(children) => {
                if d.meta.title.trim().is_empty() {
                    return Err(MenuError::Invalid("empty submenu title".into()));
                }
                validate_entries(children, true, ids, has_about)?;
            }
        }
    }
    Ok(())
}

struct LeafMatch<'a> {
    index: usize,
    id: &'a str,
    enabled: bool,
}

fn walk_leaves<'a>(
    entries: &'a [Description],
    ancestors_enabled: bool,
    next_index: &mut usize,
    visit: &mut impl FnMut(usize, &'a Description, bool),
) {
    for d in entries {
        match &d.kind {
            EntryKind::Separator => {}
            EntryKind::Action => {
                let index = if d.meta.stateless {
                    usize::MAX
                } else {
                    let index = *next_index;
                    *next_index += 1;
                    index
                };
                visit(index, d, ancestors_enabled && d.meta.enabled);
            }
            EntryKind::Submenu(children) => {
                walk_leaves(children, ancestors_enabled && d.meta.enabled, next_index, visit);
            }
        }
    }
}

fn lookup(state: &CoreState, selector: &str) -> Result<(usize, String), MenuError> {
    if !state.presence.running() {
        return Err(MenuError::NotRunning);
    }
    let mut by_id: Option<LeafMatch<'_>> = None;
    let mut by_title: Option<LeafMatch<'_>> = None;
    let mut title_ambiguous = false;
    let mut next_index = 0;
    walk_leaves(&state.descriptions, true, &mut next_index, &mut |index, d, enabled| {
        if by_id.is_none() && d.meta.id == selector {
            by_id = Some(LeafMatch { index, id: &d.meta.id, enabled });
        }
        if d.meta.title == selector {
            if by_title.is_some() {
                title_ambiguous = true;
            } else {
                by_title = Some(LeafMatch { index, id: &d.meta.id, enabled });
            }
        }
    });
    let found = if let Some(found) = by_id {
        found
    } else if title_ambiguous {
        return Err(MenuError::AmbiguousTitle(selector.into()));
    } else {
        by_title.ok_or_else(|| MenuError::UnknownItem(selector.into()))?
    };
    if !found.enabled {
        return Err(MenuError::Disabled(selector.into()));
    }
    Ok((found.index, found.id.to_owned()))
}

type Dispatch = Arc<dyn Fn(Attempt, String) + Send + Sync>;

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) fn enqueue_core(
    core: &Arc<HubCore>,
    selector: &str,
    expected: Option<Attempt>,
) -> Result<(), MenuError> {
    let state = crate::sync::lock_unpoisoned(&core.state);
    let revision = state.revision.current();
    if expected.is_some_and(|r| r != revision) {
        return Ok(());
    }
    let (index, id) = lookup(&state, selector)?;
    #[cfg(any(feature = "devtools", test))]
    let stateless = (index == usize::MAX)
        .then(|| state.stateless_actions.get(&id).cloned())
        .flatten();
    #[cfg(not(any(feature = "devtools", test)))]
    let _ = index;
    let dispatch = state.dispatch.clone();
    drop(state);
    #[cfg(any(feature = "devtools", test))]
    if let Some(fire) = stateless {
        let weak = Arc::downgrade(core);
        fire(Box::new(move || {
            let Some(core) = weak.upgrade() else {
                return false;
            };
            let state = crate::sync::lock_unpoisoned(&core.state);
            state.presence.running() && state.revision.current() == revision
        }));
        return Ok(());
    }
    if let Some(dispatch) = dispatch {
        dispatch(revision, id);
    }
    Ok(())
}

fn dispatch_typed<S: 'static>(shared: &Arc<Shared<S>>, revision: Attempt, id: String) {
    let weak = Arc::downgrade(shared);
    AppHandle { shared: shared.clone() }.update(move |s, tx| {
        let Some(shared) = weak.upgrade() else { return };
        if let Some(action) = shared.menus.hub().resolve_action(revision, &id) {
            // A menu pick or key equivalent is user input traveling via `AppHandle::update`;
            // ask for motion so it animates like `on_press`/`on_key` unless the handler opts out
            // with `tx.instant()` or `tx.settle()`.
            tx.animated();
            action.call(s, tx);
        }
    });
}

#[cfg(test)]
pub(crate) fn fire<S: 'static>(shared: &Arc<Shared<S>>, selector: &str) -> Result<(), MenuError> {
    enqueue_core(&shared.menus.hub().core, selector, None)
}