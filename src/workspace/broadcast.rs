//! MultiExec: what is typed into one pane also goes to other panes.
//!
//! Which panes receive is the scope's default (every pane of the active tab, every pane of every
//! tab, or none) changed pane by pane with the checkbox on each pane's header. Typing into a pane
//! that doesn't receive stays in that pane, so a pane can be taken out to type something there
//! alone.

use std::collections::HashMap;

use super::PaneId;

/// Which panes receive by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    /// Every pane of the active tab.
    #[default]
    Tab,
    /// Every pane of every tab.
    AllTabs,
    /// Only the panes ticked one by one.
    Picked,
}

impl Scope {
    pub const ALL: [Scope; 3] = [Scope::Tab, Scope::AllTabs, Scope::Picked];

    pub fn label(self) -> &'static str {
        match self {
            Scope::Tab => "All panes in this tab",
            Scope::AllTabs => "All panes in all tabs",
            Scope::Picked => "Only the panes I tick",
        }
    }
}

#[derive(Debug, Default)]
pub struct MultiExec {
    pub on: bool,
    scope: Scope,
    /// Panes ticked on or off by hand, overriding the scope's default.
    picks: HashMap<PaneId, bool>,
}

impl MultiExec {
    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// A new scope starts from its own default.
    pub fn set_scope(&mut self, scope: Scope) {
        if scope != self.scope {
            self.scope = scope;
            self.picks.clear();
        }
    }

    /// Whether `pane` gets what is typed (`active`: it is in the active tab).
    pub fn receives(&self, pane: PaneId, active: bool) -> bool {
        if !self.on {
            return false;
        }
        let default = match self.scope {
            // Other tabs are out of this scope altogether.
            Scope::Tab if !active => return false,
            Scope::Tab | Scope::AllTabs => true,
            Scope::Picked => false,
        };
        self.picks.get(&pane).copied().unwrap_or(default)
    }

    /// Ticks a pane in or out (it takes effect with the next key).
    pub fn toggle(&mut self, pane: PaneId, active: bool) {
        let now = self.receives(pane, active);
        self.picks.insert(pane, !now);
    }

    /// A closed pane's tick goes with it.
    pub fn forget(&mut self, pane: PaneId) {
        self.picks.remove(&pane);
    }

    /// The panes that get a copy of what was typed into `from`, from `panes` (each with whether
    /// it is in the active tab) in their order. None if `from` itself doesn't receive.
    pub fn targets(
        &self,
        panes: impl IntoIterator<Item = (PaneId, bool)>,
        from: PaneId,
    ) -> Vec<PaneId> {
        if !self.receives(from, true) {
            return Vec::new();
        }
        panes
            .into_iter()
            .filter(|&(p, active)| p != from && self.receives(p, active))
            .map(|(p, _)| p)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tab 1 (active): a, b, c; tab 2: d, e.
    fn panes() -> ([PaneId; 5], Vec<(PaneId, bool)>) {
        let ids = [(); 5].map(|_| PaneId::next());
        let list = ids.iter().enumerate().map(|(i, p)| (*p, i < 3)).collect();
        (ids, list)
    }

    #[test]
    fn off_sends_nowhere() {
        let (ids, list) = panes();
        let m = MultiExec::default();
        assert!(m.targets(list, ids[0]).is_empty());
        assert!(!m.receives(ids[0], true));
    }

    #[test]
    fn tab_scope_reaches_the_other_panes_of_the_tab() {
        let ([a, b, c, d, _], list) = panes();
        let mut m = MultiExec {
            on: true,
            ..Default::default()
        };
        assert_eq!(m.targets(list.clone(), a), [b, c]);
        // Taking one out works at once; ticking it again brings it back.
        m.toggle(b, true);
        assert_eq!(m.targets(list.clone(), a), [c]);
        // A pane taken out keeps what is typed into it to itself.
        assert!(m.targets(list.clone(), b).is_empty());
        m.toggle(b, true);
        assert_eq!(m.targets(list.clone(), c), [a, b]);
        // Other tabs can't be ticked into this scope.
        m.toggle(d, false);
        assert_eq!(m.targets(list, a), [b, c]);
    }

    #[test]
    fn all_tabs_and_picked_scopes() {
        let ([a, b, c, d, e], list) = panes();
        let mut m = MultiExec {
            on: true,
            ..Default::default()
        };
        m.toggle(c, true);
        m.set_scope(Scope::AllTabs);
        // The new scope starts from its default: c is back in.
        assert_eq!(m.targets(list.clone(), a), [b, c, d, e]);
        m.toggle(e, false);
        assert_eq!(m.targets(list.clone(), d), [a, b, c]);

        m.set_scope(Scope::Picked);
        assert!(m.targets(list.clone(), a).is_empty());
        m.toggle(a, true);
        m.toggle(d, false);
        assert_eq!(m.targets(list.clone(), a), [d]);
        assert!(m.targets(list.clone(), b).is_empty(), "b isn't ticked");
        m.forget(d);
        assert!(m.targets(list, a).is_empty());
    }
}
