//! Shared menu-snapshot storage, validation, lookup, and typed action dispatch.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::app::Shared;
use crate::machine::{Attempt, Seq};

use super::{
    Description, EntryKind, Location, MenuAction, MenuError, NATIVE_SUPPORTED,
};

/// Whether an App's window is running, and whether it runs with no native menu bar.
#[doc(hidden)] pub enum Presence {
    /// No window of the App runs: `set_menu` says NotRunning and a click goes nowhere.
    Absent,
    /// A window runs. Headless runs the menu actions on the state thread with no bar.
    Running { headless: bool },
}

impl Presence {
    #[doc(hidden)] pub fn running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    #[doc(hidden)] pub fn headless(&self) -> bool {
        matches!(self, Self::Running { headless: true })
    }
}

#[doc(hidden)] pub struct CoreState {
    #[doc(hidden)] pub descriptions: Vec<Description>,
    /// Opt-in leftmost app-menu title for non-macOS/iOS menu bars (`App::app_menu_title` /
    /// `AppHandle::set_app_menu_title`), normalized so empty/whitespace is stored as `None`.
    #[doc(hidden)] pub app_menu_title: Option<String>,
    /// Incremented whenever `descriptions` is cleared without holding the typed actions lock, so
    /// the typed table discards stale actions before its next read or write.
    clear_gen: u64,
    /// Each new set of items is a new attempt: a click on an item from an earlier set, or a
    /// guard that drained one, is stale. It is the version of `descriptions`, so it outlives a run.
    #[doc(hidden)] pub revision: Seq,
    #[doc(hidden)] pub presence: Presence,
    /// Number of live `MenuGuard`s attached to this core across the app's windows.
    #[doc(hidden)] pub guards: usize,
    #[doc(hidden)] pub errors: Vec<MenuError>,
    dispatch: Option<Dispatch>,
    #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
    stateless_actions: rune_core::fx::FxHashMap<String, crate::app::shell_hooks::StatelessMenuFire>,
}

impl CoreState {
    #[doc(hidden)] pub fn attach_guard(&mut self, headless: bool) {
        self.guards += 1;
        self.presence = Presence::Running { headless };
    }

    /// Releases one guard; returns whether it was the last one and cleared the core.
    #[doc(hidden)] pub fn detach_guard(&mut self) -> bool {
        self.guards = self.guards.saturating_sub(1);
        if self.guards == 0 {
            self.presence = Presence::Absent;
            self.clear();
            true
        } else {
            false
        }
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.descriptions.clear();
        #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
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

#[doc(hidden)] pub struct HubCore {
    #[doc(hidden)] pub state: Mutex<CoreState>,
    #[doc(hidden)] pub app_menu_title_gen: AtomicU64,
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
                guards: 0,
                errors: Vec::new(),
                dispatch: None,
                #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
                stateless_actions: rune_core::fx::FxHashMap::default(),
            }),
            app_menu_title_gen: AtomicU64::new(0),
        }
    }
}

impl HubCore {
    #[doc(hidden)] pub fn take_errors(&self) -> Vec<MenuError> {
        std::mem::take(&mut crate::sync::lock_unpoisoned(&self.state).errors)
    }

    #[doc(hidden)] pub fn set_app_menu_title(&self, title: Option<String>) -> bool {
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

    #[doc(hidden)] pub fn sync_app_menu_title(&self, runtime_core: &mut crate::runtime::RuntimeCore) -> bool {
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

#[cfg_attr(all(feature = "desktop-shell", not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub struct Hub<S> {
    #[doc(hidden)] pub core: Arc<HubCore>,
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub actions: crate::app::menu::MenuActions<S>,
}

impl HubCore {
    #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn push_stateless(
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

impl HubCore {
    #[doc(hidden)] pub fn push_core(
        &self,
        description: Description,
        make_dispatch: &mut dyn FnMut() -> Dispatch,
        update_actions: &mut dyn FnMut(u64),
    ) {
        let mut state = crate::sync::lock_unpoisoned(&self.state);
        if state.dispatch.is_none() {
            state.dispatch = Some(make_dispatch());
        }
        update_actions(state.clear_gen);
        state.descriptions.push(description);
        state.revision.next();
    }

    #[doc(hidden)] pub fn set_core(
        &self,
        descriptions: Vec<Description>,
        make_dispatch: &mut dyn FnMut() -> Dispatch,
        replace_actions: &mut dyn FnMut(u64),
    ) -> Result<(), MenuError> {
        let old = {
            let mut state = crate::sync::lock_unpoisoned(&self.state);
            state.check_set(&descriptions)?;
            if state.dispatch.is_none() {
                state.dispatch = Some(make_dispatch());
            }
            replace_actions(state.clear_gen);
            let old_descriptions = std::mem::replace(&mut state.descriptions, descriptions);
            #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
            let old_stateless = std::mem::take(&mut state.stateless_actions);
            #[cfg(not(any(feature = "devtools", test, feature = "test-hooks")))]
            let old_stateless = ();
            state.revision.next();
            (old_descriptions, old_stateless)
        };
        drop(old);
        Ok(())
    }

    #[doc(hidden)] pub fn resolve_core(
        &self,
        revision: Attempt,
        id: &str,
        on_found: &mut dyn FnMut(u64, usize),
    ) {
        let state = crate::sync::lock_unpoisoned(&self.state);
        if !state.presence.running() || state.revision.current() != revision {
            return;
        }
        if let Ok((index, _)) = lookup(&state, id) {
            on_found(state.clear_gen, index);
        }
    }
}

#[cfg_attr(all(feature = "desktop-shell", not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub trait MenusHubExt<S> {
    fn hub(&self) -> &Hub<S>;
}

impl<S: 'static> MenusHubExt<S> for crate::app::shell_hooks::MenusHub<S> {
    fn hub(&self) -> &Hub<S> {
        let actions = Arc::clone(self.get_or_init_actions(|| {
            Arc::new(Mutex::new((0u64, Vec::<MenuAction<S>>::new())))
        }));
        self.get_or_init_hub(
            || Arc::new(HubCore::default()),
            |core| Hub {
                core: Arc::clone(core)
                    .downcast::<HubCore>()
                    .expect("MenusHub core must be native_menu::hub::HubCore"),
                actions,
            },
        )
    }
}

#[doc(hidden)] pub fn validate(descriptions: &[Description]) -> Result<(), MenuError> {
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
    let mut stack: Vec<(&'a Description, bool)> =
        descriptions.iter().rev().map(|d| (d, nested)).collect();
    while let Some((d, is_nested)) = stack.pop() {
        if is_nested {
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
                stack.extend(children.iter().rev().map(|child| (child, true)));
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
    let mut stack: Vec<(&'a Description, bool)> =
        entries.iter().rev().map(|d| (d, ancestors_enabled)).collect();
    while let Some((d, parent_enabled)) = stack.pop() {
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
                visit(index, d, parent_enabled && d.meta.enabled);
            }
            EntryKind::Submenu(children) => {
                let child_enabled = parent_enabled && d.meta.enabled;
                stack.extend(children.iter().rev().map(|child| (child, child_enabled)));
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

#[doc(hidden)] pub type Dispatch = Arc<dyn Fn(Attempt, String) + Send + Sync>;

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn enqueue_core(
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
    #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
    let stateless = (index == usize::MAX)
        .then(|| state.stateless_actions.get(&id).cloned())
        .flatten();
    #[cfg(not(any(feature = "devtools", test, feature = "test-hooks")))]
    let _ = index;
    let dispatch = state.dispatch.clone();
    drop(state);
    #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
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


#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn fire<S: 'static>(shared: &Arc<Shared<S>>, selector: &str) -> Result<(), MenuError> {
    enqueue_core(&shared.menus.hub().core, selector, None)
}
