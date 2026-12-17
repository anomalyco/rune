//! The story list as a tree: a story's path names its groups, one per `/`, so
//! `"Sidebar/Filter buttons/Compact"` lists "Compact" in "Filter buttons", inside "Sidebar".
//! A group is known by its path prefix (`"Sidebar/Filter buttons"`), which folds keep, and
//! every level folds.

use super::*;

impl<S: 'static> Playground<S> {
    /// Lists these top-level groups first, in this order, then the rest in the order they first
    /// appear. Scenes and stories are alike here: `&["Prototypes", "Scenes"]` lists the
    /// "Prototypes" stories above the scenes. Inside a group, stories keep the order they're
    /// declared in. A name that isn't a group is passed over (and logged in debug builds).
    pub fn group_order(mut self, groups: &[&'static str]) -> Self {
        self.inner_mut().group_order = groups.to_vec();
        self
    }
}

impl LiveCore {
    /// Story `i`'s groups, outermost first, each by its path prefix: `"Sidebar"`, then
    /// `"Sidebar/Filter buttons"`.
    #[doc(hidden)] pub fn groups_of(&self, i: usize) -> Vec<&'static str> {
        self.group_prefixes(i).collect()
    }

    /// [`groups_of`](Self::groups_of) without the `Vec`: story `i`'s groups, outermost first.
    fn group_prefixes(&self, i: usize) -> impl Iterator<Item = &'static str> + use<> {
        let group = self.group(i);
        group
            .match_indices('/')
            .map(move |(at, _)| &group[..at])
            .chain(std::iter::once(group))
    }

    /// Stories in list order: each group gathered where its first story is, at every level, and
    /// stories and groups inside one kept in the order they first appear, except that the
    /// top-level groups `first` names come first, in its order ([`Playground::group_order`]).
    #[doc(hidden)] pub fn tree_order(&self, listed: &[usize], first: &[&'static str]) -> Vec<usize> {
        if cfg!(debug_assertions) {
            for name in first.iter().filter(|&&name| !listed.iter().any(|&i| self.group_prefixes(i).next() == Some(name))) {
                eprintln!("rune: Playground::group_order names {name:?}, which isn't a group in the list");
            }
        }
        let mut out = Vec::with_capacity(listed.len());
        self.gather(listed, 0, first, &mut out);
        out
    }

    fn gather(&self, items: &[usize], depth: usize, first: &[&'static str], out: &mut Vec<usize>) {
        // A story here, or a group's stories, in the order they first appear.
        let mut runs: Vec<(Option<&'static str>, Vec<usize>)> = Vec::new();
        for &i in items {
            match self.group_prefixes(i).nth(depth) {
                Some(group) => match runs.iter_mut().find(|(g, _)| *g == Some(group)) {
                    Some((_, inside)) => inside.push(i),
                    None => runs.push((Some(group), vec![i])),
                },
                None => runs.push((None, vec![i])),
            }
        }
        if depth == 0 {
            rune_core::sort::sort_by_u64_key_stable(&mut runs, |(g, _)| {
                g.and_then(|g| first.iter().position(|&f| f == g))
                    .map_or(u64::MAX, |p| p as u64)
            });
        }
        for (group, inside) in runs {
            match group {
                Some(_) => self.gather(&inside, depth + 1, first, out),
                None => out.extend(inside),
            }
        }
    }

    /// What the filter field holds, trimmed.
    #[doc(hidden)] pub fn query(&self) -> &str {
        self.controls.filter.text.trim()
    }

    /// Empties the filter field; true when it held something.
    #[doc(hidden)] pub fn clear_filter(&mut self) -> bool {
        if self.controls.filter.text.is_empty() { return false; }
        self.controls.filter.replace_text(String::new());
        true
    }

    /// The first story the filter keeps, unless the selected one is among them.
    #[doc(hidden)] pub fn first_match(&self) -> Option<usize> {
        let matcher = QueryMatcher::new(self.query());
        if self.header.is_none() && self.selected < self.count() && matcher.matches(self.path(self.selected)) {
            return None;
        }
        self.order.iter().copied().find(|&i| matcher.matches(self.path(i)))
    }

    /// The first story the list shows, which ↓ from the filter goes to.
    #[doc(hidden)] pub fn first_shown(&self) -> Option<usize> {
        self.rows().into_iter().find_map(|r| match r {
            Row::Story(i, _) => Some(i),
            Row::Header(..) => None,
        })
    }

    /// Whether `group` is folded, as the list shows it: a filter shows every match.
    #[doc(hidden)] pub fn is_folded(&self, group: &str) -> bool {
        self.query().is_empty() && self.folded.contains(&group)
    }

    /// Whether story `i` is in `group`, directly or in a group inside it.
    #[doc(hidden)] pub fn is_in(&self, i: usize, group: &str) -> bool {
        let own = self.group(i);
        own == group || own.strip_prefix(group).is_some_and(|rest| rest.starts_with('/'))
    }

    /// The stories in `group` that the filter keeps, which its header counts.
    #[doc(hidden)] pub fn count_in(&self, group: &str) -> usize {
        let matcher = QueryMatcher::new(self.query());
        self.order.iter().filter(|&&i| self.is_in(i, group) && matcher.matches(self.path(i))).count()
    }

    /// The first story in `group`, filter or not, which keys its header.
    fn first_in(&self, group: &str) -> usize {
        self.order.iter().copied().find(|&i| self.is_in(i, group)).unwrap_or(0)
    }

    /// The group around `group`, if it's not at the top.
    #[doc(hidden)] pub fn parent(group: &'static str) -> Option<&'static str> {
        group.rfind('/').map(|at| &group[..at])
    }

    /// The list's rows: each group's header, then what's in it unless it, or a group around it,
    /// is folded. A filter keeps its matches and the headers above them.
    #[doc(hidden)] pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut open: Vec<&'static str> = Vec::new();
        // One scratch buffer for every story's groups instead of a `Vec` per story per frame.
        let mut groups: Vec<&'static str> = Vec::new();
        let matcher = QueryMatcher::new(self.query());
        for &i in self.order.iter().filter(|&&i| matcher.matches(self.path(i))) {
            groups.clear();
            groups.extend(self.group_prefixes(i));
            let same = open.iter().zip(&groups).take_while(|(a, b)| a == b).count();
            open.truncate(same);
            for depth in same..groups.len() {
                if !groups[..depth].iter().any(|g| self.is_folded(g)) { rows.push(Row::Header(groups[depth], self.first_in(groups[depth]), depth)); }
                open.push(groups[depth]);
            }
            if !groups.iter().any(|g| self.is_folded(g)) { rows.push(Row::Story(i, groups.len())); }
        }
        rows
    }

    /// The outermost folded group that hides story `i`'s row, or `group`'s header, if one does.
    fn hidden_by(&self, groups: &[&'static str]) -> Option<&'static str> {
        groups.iter().copied().find(|g| self.is_folded(g))
    }

    /// After folds change: a selection whose row a fold hid moves to the header that hides it.
    #[doc(hidden)] pub fn settle(&mut self) {
        if !self.is_open() { return; }
        let hider = match self.header {
            Some(h) => {
                let mut around: Vec<&'static str> = std::iter::successors(Self::parent(h), |g| Self::parent(g)).collect();
                around.reverse();
                self.hidden_by(&around)
            }
            None if self.selected < self.count() => self.hidden_by(&self.groups_of(self.selected)),
            None => None,
        };
        if let Some(g) = hider { self.header = Some(g); }
    }

    /// Every group in the list, outermost first, as folds name them.
    #[doc(hidden)] pub fn all_groups(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        for &i in &self.order {
            for g in self.group_prefixes(i) {
                if !out.contains(&g) { out.push(g); }
            }
        }
        out
    }
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let (hb, nb) = (haystack.as_bytes(), needle.as_bytes());
    hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

enum QueryMatcher<'a> {
    Empty,
    Ascii(&'a str),
    Unicode(String),
}

impl<'a> QueryMatcher<'a> {
    fn new(query: &'a str) -> Self {
        if query.is_empty() {
            Self::Empty
        } else if query.is_ascii() {
            Self::Ascii(query)
        } else {
            Self::Unicode(query.to_lowercase())
        }
    }

    fn matches(&self, path: &str) -> bool {
        match self {
            Self::Empty => true,
            Self::Ascii(q) if path.is_ascii() => q.split_whitespace().all(|word| contains_ascii_ci(path, word)),
            Self::Ascii(q) => {
                let lower = path.to_lowercase();
                q.split_whitespace().all(|word| {
                    if !word.bytes().any(|b| b.is_ascii_uppercase()) {
                        lower.contains(word)
                    } else {
                        contains_ascii_ci(&lower, word)
                    }
                })
            }
            Self::Unicode(q) => {
                let lower = path.to_lowercase();
                q.split_whitespace().all(|word| lower.contains(word))
            }
        }
    }
}

/// A row of the story list. A header carries its first story, which keys it, and its depth;
/// a story its depth, the number of groups it's in.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Row {
    Header(&'static str, usize, usize),
    Story(usize, usize),
}

impl Row {
    /// A header's element key: by its first story, with its depth below the top.
    #[doc(hidden)] pub fn header_key(first: usize, depth: usize) -> String {
        if depth == 0 { format!("playground-group-{first}") } else { format!("playground-group-{first}-{depth}") }
    }

    /// A header's count key: [`header_key`](Self::header_key) with `count` for `group`, in one
    /// `format!` instead of formatting the header key and then `replace`-ing into a second string.
    #[doc(hidden)] pub fn count_key(first: usize, depth: usize) -> String {
        if depth == 0 {
            format!("playground-count-{first}")
        } else {
            format!("playground-count-{first}-{depth}")
        }
    }
}
