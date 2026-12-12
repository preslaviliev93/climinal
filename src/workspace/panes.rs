//! A tab's panes: a binary tree of splits whose leaves are panes.
//!
//! The tree holds only pane ids; the panes themselves live in a list beside it, so splitting and
//! closing move ids around and never a pane (each owns a running session).
//!
//! Geometry (which pane is left of which, where the dividers are) comes from laying the tree out
//! in a rectangle, so focus moves by what is on screen, not by the tree's shape.

use std::sync::atomic::{AtomicU64, Ordering};

use eframe::egui::{Pos2, Rect};
use serde::{Deserialize, Serialize};

/// Stable identity of a pane, unique in the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PaneId(pub u64);

impl PaneId {
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// How a split arranges its two halves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    /// Side by side: `a` on the left, `b` on the right (a vertical divider).
    Row,
    /// Stacked: `a` above, `b` below (a horizontal divider).
    Column,
}

/// A direction on screen: where a new pane goes, or where the focus moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

impl Side {
    pub fn layout(self) -> Layout {
        match self {
            Side::Left | Side::Right => Layout::Row,
            Side::Up | Side::Down => Layout::Column,
        }
    }

    /// The new (or neighbouring) pane is the split's second half.
    fn after(self) -> bool {
        matches!(self, Side::Right | Side::Down)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Leaf(PaneId),
    Split {
        layout: Layout,
        /// The share of `a`, between [`MIN_RATIO`] and `1 - MIN_RATIO`.
        ratio: f32,
        a: Box<Node>,
        b: Box<Node>,
    },
}

/// A pane tree holding the panes themselves: what is saved and restored (workspace.toml).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tree<T> {
    Pane(T),
    Split {
        layout: Layout,
        ratio: f32,
        a: Box<Tree<T>>,
        b: Box<Tree<T>>,
    },
}

impl<T> Tree<T> {
    /// The same tree with each pane turned into something else.
    pub fn map<U>(self, f: &mut impl FnMut(T) -> U) -> Tree<U> {
        match self {
            Tree::Pane(t) => Tree::Pane(f(t)),
            Tree::Split {
                layout,
                ratio,
                a,
                b,
            } => Tree::Split {
                layout,
                ratio,
                a: Box::new(a.map(f)),
                b: Box::new(b.map(f)),
            },
        }
    }
}

/// The smallest share a split gives either half.
pub const MIN_RATIO: f32 = 0.05;

/// What [`Panes::close`] did.
#[derive(Debug, PartialEq)]
pub enum Close<T> {
    /// The pane was removed; its sibling took its place.
    Closed(T),
    /// It is the only pane: nothing was removed (the tab is what closes).
    LastPane,
    NotFound,
}

/// A divider between the two halves of a split, as laid out.
#[derive(Debug, Clone, PartialEq)]
pub struct Divider {
    /// The turns from the root to the split (`false` = `a`, `true` = `b`).
    pub path: Vec<bool>,
    pub layout: Layout,
    /// The gap between the halves (where the divider is drawn and grabbed).
    pub rect: Rect,
    /// The whole split: a drag position becomes a ratio of it.
    pub span: Rect,
}

impl Divider {
    /// The ratio that puts this divider's centre at `pos`, with dividers `gap` wide.
    pub fn ratio_at(&self, pos: Pos2, gap: f32) -> f32 {
        let (start, len, at) = match self.layout {
            Layout::Row => (self.span.left(), self.span.width(), pos.x),
            Layout::Column => (self.span.top(), self.span.height(), pos.y),
        };
        let usable = (len - gap).max(1.0);
        ((at - start - gap / 2.0) / usable).clamp(MIN_RATIO, 1.0 - MIN_RATIO)
    }
}

/// The panes of a tab. There is always at least one, and one of them has the focus.
#[derive(Debug)]
pub struct Panes<T> {
    root: Node,
    /// In the order they were opened.
    panes: Vec<(PaneId, T)>,
    focus: PaneId,
    /// Most recently focused first: breaks ties when moving the focus.
    recent: Vec<PaneId>,
    /// One pane shown alone over the whole area, the others kept with their sizes.
    zoomed: Option<PaneId>,
}

/// Comparisons of layout positions (they are sums of f32 ratios).
const EPS: f32 = 1e-4;

impl<T> Panes<T> {
    /// Panes laid out as `tree` says, the `focus`-th in screen order focused (ratios clamped).
    pub fn from_tree(tree: Tree<T>, focus: usize) -> Self {
        fn build<T>(tree: Tree<T>, panes: &mut Vec<(PaneId, T)>) -> Node {
            match tree {
                Tree::Pane(t) => {
                    let id = PaneId::next();
                    panes.push((id, t));
                    Node::Leaf(id)
                }
                Tree::Split {
                    layout,
                    ratio,
                    a,
                    b,
                } => {
                    let ratio = if ratio.is_finite() { ratio } else { 0.5 };
                    Node::Split {
                        layout,
                        ratio: ratio.clamp(MIN_RATIO, 1.0 - MIN_RATIO),
                        a: Box::new(build(*a, panes)),
                        b: Box::new(build(*b, panes)),
                    }
                }
            }
        }
        let mut panes = Vec::new();
        let root = build(tree, &mut panes);
        let ids: Vec<PaneId> = panes.iter().map(|(id, _)| *id).collect();
        let focus = ids
            .get(focus)
            .or(ids.first())
            .copied()
            .expect("a tree has a pane");
        Self {
            root,
            panes,
            focus,
            recent: vec![focus],
            zoomed: None,
        }
    }

    /// The layout with each pane turned into what `f` makes of it, and the focused pane's
    /// place in screen order.
    pub fn to_tree<U>(&self, mut f: impl FnMut(PaneId, &T) -> U) -> (Tree<U>, usize) {
        fn walk<T, U>(p: &Panes<T>, node: &Node, f: &mut impl FnMut(PaneId, &T) -> U) -> Tree<U> {
            match node {
                Node::Leaf(id) => Tree::Pane(f(*id, p.get(*id).expect("every leaf has a pane"))),
                Node::Split {
                    layout,
                    ratio,
                    a,
                    b,
                } => Tree::Split {
                    layout: *layout,
                    ratio: *ratio,
                    a: Box::new(walk(p, a, f)),
                    b: Box::new(walk(p, b, f)),
                },
            }
        }
        let tree = walk(self, &self.root, &mut f);
        let focus = self
            .ids()
            .iter()
            .position(|p| *p == self.focus)
            .unwrap_or(0);
        (tree, focus)
    }

    pub fn new(pane: T) -> Self {
        let id = PaneId::next();
        Self {
            root: Node::Leaf(id),
            panes: vec![(id, pane)],
            focus: id,
            recent: vec![id],
            zoomed: None,
        }
    }

    pub fn len(&self) -> usize {
        self.panes.len()
    }

    #[cfg(test)]
    pub fn root(&self) -> &Node {
        &self.root
    }

    pub fn focus(&self) -> PaneId {
        self.focus
    }

    pub fn focused(&self) -> &T {
        self.get(self.focus)
            .expect("the focused pane is always one of the panes")
    }

    #[cfg(test)]
    pub fn focused_mut(&mut self) -> &mut T {
        let focus = self.focus;
        self.get_mut(focus)
            .expect("the focused pane is always one of the panes")
    }

    pub fn get(&self, id: PaneId) -> Option<&T> {
        self.panes.iter().find(|(p, _)| *p == id).map(|(_, t)| t)
    }

    pub fn get_mut(&mut self, id: PaneId) -> Option<&mut T> {
        self.panes
            .iter_mut()
            .find(|(p, _)| *p == id)
            .map(|(_, t)| t)
    }

    pub fn contains(&self, id: PaneId) -> bool {
        self.panes.iter().any(|(p, _)| *p == id)
    }

    /// The panes in the order they were opened.
    pub fn iter(&self) -> impl Iterator<Item = (PaneId, &T)> {
        self.panes.iter().map(|(id, t)| (*id, t))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (PaneId, &mut T)> {
        self.panes.iter_mut().map(|(id, t)| (*id, &mut *t))
    }

    /// The pane ids in screen order: left to right, top to bottom, as the tree nests them.
    pub fn ids(&self) -> Vec<PaneId> {
        let mut out = Vec::with_capacity(self.panes.len());
        leaves(&self.root, &mut out);
        out
    }

    /// Gives `id` the focus (`false` if there is no such pane). A zoomed tab zooms to it.
    pub fn set_focus(&mut self, id: PaneId) -> bool {
        if !self.contains(id) {
            return false;
        }
        self.focus = id;
        self.recent.retain(|p| *p != id);
        self.recent.insert(0, id);
        if self.zoomed.is_some() {
            self.zoomed = Some(id);
        }
        true
    }

    /// Splits `target` (the focused pane if there is no such pane) in half and puts `pane` on
    /// its `side`. The new pane gets the focus; a zoomed tab shows all its panes again.
    pub fn split(&mut self, target: PaneId, side: Side, pane: T) -> PaneId {
        let target = if self.contains(target) {
            target
        } else {
            self.focus
        };
        let id = PaneId::next();
        let leaf = leaf_mut(&mut self.root, target).expect("every pane has a leaf");
        let old = std::mem::replace(leaf, Node::Leaf(id));
        let new = Node::Leaf(id);
        let (a, b) = if side.after() { (old, new) } else { (new, old) };
        *leaf = Node::Split {
            layout: side.layout(),
            ratio: 0.5,
            a: Box::new(a),
            b: Box::new(b),
        };
        self.panes.push((id, pane));
        self.zoomed = None;
        self.set_focus(id);
        id
    }

    /// Closes a pane: its sibling takes its place. If it had the focus, the pane now covering
    /// where it was gets it.
    pub fn close(&mut self, id: PaneId) -> Close<T> {
        if !self.contains(id) {
            return Close::NotFound;
        }
        if self.panes.len() == 1 {
            return Close::LastPane;
        }
        let unit = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        let centre = layout_rects(&self.root, unit, 0.0)
            .into_iter()
            .find(|(p, _)| *p == id)
            .map(|(_, r)| r.center());
        remove_leaf(&mut self.root, id);
        let i = self
            .panes
            .iter()
            .position(|(p, _)| *p == id)
            .expect("checked above");
        let (_, pane) = self.panes.remove(i);
        self.recent.retain(|p| *p != id);
        if self.zoomed == Some(id) {
            self.zoomed = None;
        }
        if self.focus == id {
            let rects = layout_rects(&self.root, unit, 0.0);
            let next = centre
                .and_then(|c| rects.iter().find(|(_, r)| r.expand(EPS).contains(c)))
                .or(rects.first())
                .map(|(p, _)| *p)
                .expect("a pane is left");
            self.focus = next;
            self.set_focus(next);
        }
        Close::Closed(pane)
    }

    /// Moves the focus to the pane next to the focused one on `side`; `false` at the edge.
    /// Of several, the nearest wins, then one level with the focused pane's centre, then the
    /// one focused most recently.
    pub fn move_focus(&mut self, side: Side) -> bool {
        let unit = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        let rects = layout_rects(&self.root, unit, 0.0);
        let Some(cur) = rects
            .iter()
            .find(|(p, _)| *p == self.focus)
            .map(|(_, r)| *r)
        else {
            return false;
        };
        let recency = |id: PaneId| {
            self.recent
                .iter()
                .position(|p| *p == id)
                .unwrap_or(usize::MAX)
        };
        let best = rects
            .iter()
            .filter(|(p, _)| *p != self.focus)
            .filter_map(|(p, r)| {
                // Distance along `side`, and the overlap across it.
                let (gap, lo, hi, cur_lo, cur_hi) = match side {
                    Side::Right => (
                        r.left() - cur.right(),
                        r.top(),
                        r.bottom(),
                        cur.top(),
                        cur.bottom(),
                    ),
                    Side::Left => (
                        cur.left() - r.right(),
                        r.top(),
                        r.bottom(),
                        cur.top(),
                        cur.bottom(),
                    ),
                    Side::Down => (
                        r.top() - cur.bottom(),
                        r.left(),
                        r.right(),
                        cur.left(),
                        cur.right(),
                    ),
                    Side::Up => (
                        cur.top() - r.bottom(),
                        r.left(),
                        r.right(),
                        cur.left(),
                        cur.right(),
                    ),
                };
                let overlap = hi.min(cur_hi) - lo.max(cur_lo);
                if gap < -EPS || overlap <= EPS {
                    return None;
                }
                let mid = (cur_lo + cur_hi) / 2.0;
                // A centre on a boundary is level with both sides of it.
                let level = lo - EPS <= mid && mid <= hi + EPS;
                Some((*p, gap, level, recency(*p)))
            })
            .min_by(|x, y| {
                let near = |g: f32| (g / EPS).round() as i64;
                near(x.1)
                    .cmp(&near(y.1))
                    .then(y.2.cmp(&x.2))
                    .then(x.3.cmp(&y.3))
            })
            .map(|(p, ..)| p);
        match best {
            Some(p) => self.set_focus(p),
            None => false,
        }
    }

    /// Where each pane goes in `area`, with `gap` between halves. A zoomed tab has only the
    /// zoomed pane, over all of it.
    pub fn rects(&self, area: Rect, gap: f32) -> Vec<(PaneId, Rect)> {
        match self.zoomed {
            Some(id) => vec![(id, area)],
            None => layout_rects(&self.root, area, gap),
        }
    }

    /// The dividers in `area` (none while zoomed).
    pub fn dividers(&self, area: Rect, gap: f32) -> Vec<Divider> {
        let mut out = Vec::new();
        if self.zoomed.is_none() {
            dividers(&self.root, area, gap, &mut Vec::new(), &mut out);
        }
        out
    }

    /// Sets the ratio of the split at `path` (clamped).
    pub fn set_ratio(&mut self, path: &[bool], ratio: f32) {
        let mut node = &mut self.root;
        for &second in path {
            match node {
                Node::Split { a, b, .. } => node = if second { b } else { a },
                Node::Leaf(_) => return,
            }
        }
        if let Node::Split { ratio: r, .. } = node {
            *r = ratio.clamp(MIN_RATIO, 1.0 - MIN_RATIO);
        }
    }

    /// Gives every pane in a row (or column) of splits the same size.
    pub fn equalize(&mut self) {
        equalize(&mut self.root);
    }

    pub fn zoomed(&self) -> Option<PaneId> {
        self.zoomed
    }

    /// Shows the focused pane alone, or all panes again (sizes unchanged). `false` if there is
    /// only one pane.
    pub fn toggle_zoom(&mut self) -> bool {
        if self.panes.len() < 2 {
            self.zoomed = None;
            return false;
        }
        self.zoomed = match self.zoomed {
            Some(_) => None,
            None => Some(self.focus),
        };
        true
    }
}

fn leaves(node: &Node, out: &mut Vec<PaneId>) {
    match node {
        Node::Leaf(id) => out.push(*id),
        Node::Split { a, b, .. } => {
            leaves(a, out);
            leaves(b, out);
        }
    }
}

fn leaf_mut(node: &mut Node, id: PaneId) -> Option<&mut Node> {
    match node {
        Node::Leaf(p) if *p == id => Some(node),
        Node::Leaf(_) => None,
        Node::Split { a, b, .. } => match leaf_mut(a, id) {
            Some(n) => Some(n),
            None => leaf_mut(b, id),
        },
    }
}

/// Replaces the split holding leaf `id` with the leaf's sibling.
fn remove_leaf(node: &mut Node, id: PaneId) -> bool {
    let Node::Split { a, b, .. } = node else {
        return false;
    };
    let is = |n: &Node| matches!(n, Node::Leaf(p) if *p == id);
    let sibling = if is(a) {
        std::mem::replace(&mut **b, Node::Leaf(id))
    } else if is(b) {
        std::mem::replace(&mut **a, Node::Leaf(id))
    } else {
        return remove_leaf(a, id) || remove_leaf(b, id);
    };
    *node = sibling;
    true
}

/// The two halves of a split of `area`, with `gap` between them.
fn halves(layout: Layout, ratio: f32, area: Rect, gap: f32) -> (Rect, Rect) {
    match layout {
        Layout::Row => {
            let w = (area.width() - gap).max(0.0) * ratio;
            let x = area.left() + w;
            (
                Rect::from_min_max(area.min, Pos2::new(x, area.bottom())),
                Rect::from_min_max(Pos2::new(x + gap, area.top()), area.max),
            )
        }
        Layout::Column => {
            let h = (area.height() - gap).max(0.0) * ratio;
            let y = area.top() + h;
            (
                Rect::from_min_max(area.min, Pos2::new(area.right(), y)),
                Rect::from_min_max(Pos2::new(area.left(), y + gap), area.max),
            )
        }
    }
}

fn layout_rects(node: &Node, area: Rect, gap: f32) -> Vec<(PaneId, Rect)> {
    let mut out = Vec::new();
    fn walk(node: &Node, area: Rect, gap: f32, out: &mut Vec<(PaneId, Rect)>) {
        match node {
            Node::Leaf(id) => out.push((*id, area)),
            Node::Split {
                layout,
                ratio,
                a,
                b,
            } => {
                let (ra, rb) = halves(*layout, *ratio, area, gap);
                walk(a, ra, gap, out);
                walk(b, rb, gap, out);
            }
        }
    }
    walk(node, area, gap, &mut out);
    out
}

fn dividers(node: &Node, area: Rect, gap: f32, path: &mut Vec<bool>, out: &mut Vec<Divider>) {
    let Node::Split {
        layout,
        ratio,
        a,
        b,
    } = node
    else {
        return;
    };
    let (ra, rb) = halves(*layout, *ratio, area, gap);
    let rect = match layout {
        Layout::Row => Rect::from_min_max(
            Pos2::new(ra.right(), area.top()),
            Pos2::new(rb.left(), area.bottom()),
        ),
        Layout::Column => Rect::from_min_max(
            Pos2::new(area.left(), ra.bottom()),
            Pos2::new(area.right(), rb.top()),
        ),
    };
    out.push(Divider {
        path: path.clone(),
        layout: *layout,
        rect,
        span: area,
    });
    path.push(false);
    dividers(a, ra, gap, path, out);
    path.pop();
    path.push(true);
    dividers(b, rb, gap, path, out);
    path.pop();
}

/// How many panes sit next to each other along `layout` in `node`.
fn count_along(node: &Node, along: Layout) -> usize {
    match node {
        Node::Leaf(_) => 1,
        Node::Split { layout, a, b, .. } if *layout == along => {
            count_along(a, along) + count_along(b, along)
        }
        Node::Split { a, b, .. } => count_along(a, along).max(count_along(b, along)),
    }
}

fn equalize(node: &mut Node) {
    if let Node::Split {
        layout,
        ratio,
        a,
        b,
    } = node
    {
        let (na, nb) = (count_along(a, *layout), count_along(b, *layout));
        *ratio = (na as f32 / (na + nb) as f32).clamp(MIN_RATIO, 1.0 - MIN_RATIO);
        equalize(a);
        equalize(b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Vec2;

    fn area() -> Rect {
        Rect::from_min_size(Pos2::ZERO, Vec2::new(100.0, 100.0))
    }

    fn rect_of(p: &Panes<char>, id: PaneId) -> Rect {
        p.rects(area(), 0.0)
            .into_iter()
            .find(|(i, _)| *i == id)
            .map(|(_, r)| r)
            .unwrap()
    }

    fn names(p: &Panes<char>) -> String {
        p.ids().into_iter().map(|id| *p.get(id).unwrap()).collect()
    }

    fn focused(p: &Panes<char>) -> char {
        *p.focused()
    }

    /// a | b over c | d (each split's own focus is the new pane).
    fn grid() -> (Panes<char>, [PaneId; 4]) {
        let mut p = Panes::new('a');
        let a = p.focus();
        let c = p.split(a, Side::Down, 'c');
        let b = p.split(a, Side::Right, 'b');
        let d = p.split(c, Side::Right, 'd');
        (p, [a, b, c, d])
    }

    #[test]
    fn split_puts_the_new_pane_on_its_side_and_focuses_it() {
        let mut p = Panes::new('a');
        let a = p.focus();
        let b = p.split(a, Side::Right, 'b');
        assert_eq!((names(&p), focused(&p)), ("ab".into(), 'b'));
        assert_eq!(
            rect_of(&p, a),
            Rect::from_min_max(Pos2::ZERO, Pos2::new(50.0, 100.0))
        );
        assert_eq!(rect_of(&p, b).min, Pos2::new(50.0, 0.0));

        let c = p.split(b, Side::Up, 'c');
        assert_eq!(names(&p), "acb");
        assert_eq!(
            rect_of(&p, c),
            Rect::from_min_max(Pos2::new(50.0, 0.0), Pos2::new(100.0, 50.0))
        );
        p.split(a, Side::Left, 'x');
        assert_eq!((names(&p), p.len(), focused(&p)), ("xacb".into(), 4, 'x'));

        // An unknown target splits the focused pane.
        p.split(PaneId(u64::MAX), Side::Down, 'y');
        assert_eq!(names(&p), "xyacb");
    }

    #[test]
    fn gaps_are_left_between_halves() {
        let mut p = Panes::new('a');
        let a = p.focus();
        let b = p.split(a, Side::Right, 'b');
        let r = p.rects(area(), 4.0);
        assert_eq!(
            r[0],
            (a, Rect::from_min_max(Pos2::ZERO, Pos2::new(48.0, 100.0)))
        );
        assert_eq!(
            r[1],
            (
                b,
                Rect::from_min_max(Pos2::new(52.0, 0.0), Pos2::new(100.0, 100.0))
            )
        );
        let d = p.dividers(area(), 4.0);
        assert_eq!(d.len(), 1);
        assert_eq!(
            d[0].rect,
            Rect::from_min_max(Pos2::new(48.0, 0.0), Pos2::new(52.0, 100.0))
        );
        // The divider's centre at x = 75: `a` is 73 of the 96 usable.
        assert!((d[0].ratio_at(Pos2::new(75.0, 10.0), 4.0) - 73.0 / 96.0).abs() < 1e-5);
        assert_eq!(d[0].ratio_at(Pos2::new(-50.0, 10.0), 4.0), MIN_RATIO);
    }

    #[test]
    fn closing_hands_the_space_to_the_sibling() {
        let (mut p, [a, b, c, d]) = grid();
        assert_eq!(names(&p), "abcd");
        // d had the focus; c, its sibling, now covers where d was.
        assert_eq!(p.close(d), Close::Closed('d'));
        assert_eq!((names(&p), focused(&p)), ("abc".into(), 'c'));
        assert_eq!(
            rect_of(&p, c),
            Rect::from_min_max(Pos2::new(0.0, 50.0), Pos2::new(100.0, 100.0))
        );

        // Closing a pane without the focus leaves the focus alone.
        p.set_focus(c);
        assert_eq!(p.close(b), Close::Closed('b'));
        assert_eq!((names(&p), focused(&p)), ("ac".into(), 'c'));
        assert_eq!(
            rect_of(&p, a),
            Rect::from_min_max(Pos2::ZERO, Pos2::new(100.0, 50.0))
        );

        assert_eq!(p.close(b), Close::NotFound);
        assert_eq!(p.close(c), Close::Closed('c'));
        assert_eq!(p.root(), &Node::Leaf(a));
        assert_eq!(focused(&p), 'a');
        assert_eq!(p.close(a), Close::LastPane);
        assert_eq!(p.len(), 1);
    }

    #[test]
    fn closing_the_focused_pane_focuses_what_covers_it() {
        // a | (b over c): closing a gives the whole width to b and c; the focus lands on the
        // one covering a's centre (the boundary between them counts for both: the first).
        let mut p = Panes::new('a');
        let a = p.focus();
        let b = p.split(a, Side::Right, 'b');
        p.split(b, Side::Down, 'c');
        p.set_focus(a);
        p.close(a);
        assert_eq!((names(&p), focused(&p)), ("bc".into(), 'b'));
    }

    #[test]
    fn focus_moves_by_what_is_on_screen() {
        let (mut p, [a, b, c, d]) = grid();
        p.set_focus(a);
        assert!(!p.move_focus(Side::Left));
        assert!(!p.move_focus(Side::Up));
        assert!(p.move_focus(Side::Right));
        assert_eq!(p.focus(), b);
        assert!(p.move_focus(Side::Down));
        assert_eq!(p.focus(), d);
        assert!(p.move_focus(Side::Left));
        assert_eq!(p.focus(), c);
        assert!(p.move_focus(Side::Up));
        assert_eq!(p.focus(), a);
        assert!(!p.set_focus(PaneId(u64::MAX)));
    }

    #[test]
    fn nested_splits_move_to_the_nearest_then_level_then_recent() {
        // a | (b over (c | d)), with the right half split again.
        let mut p = Panes::new('a');
        let a = p.focus();
        let b = p.split(a, Side::Right, 'b');
        let c = p.split(b, Side::Down, 'c');
        let d = p.split(c, Side::Right, 'd');
        assert_eq!(names(&p), "abcd");
        // From d, left goes to c (nearest), not a.
        p.set_focus(d);
        assert!(p.move_focus(Side::Left));
        assert_eq!(p.focus(), c);
        assert!(p.move_focus(Side::Left));
        assert_eq!(p.focus(), a);
        // a touches b and c; a's centre is on their boundary, so level with both: the most
        // recently focused wins.
        assert!(p.move_focus(Side::Right));
        assert_eq!(p.focus(), c);
        p.set_focus(b);
        p.set_focus(a);
        assert!(p.move_focus(Side::Right));
        assert_eq!(p.focus(), b);
        // From b, down: c and d are both below; c was focused more recently than d.
        assert!(p.move_focus(Side::Down));
        assert_eq!(p.focus(), c);
        assert!(!p.move_focus(Side::Down));
    }

    #[test]
    fn level_beats_recent() {
        // (a over b) | (c over e), c the top 60%: from b (bottom left), c is touching and more
        // recent, but e is level with b's centre.
        let mut p = Panes::new('a');
        let a = p.focus();
        let c = p.split(a, Side::Right, 'c');
        let b = p.split(a, Side::Down, 'b');
        let e = p.split(c, Side::Down, 'e');
        p.set_ratio(&[true], 0.6);
        p.set_focus(c);
        p.set_focus(b);
        assert!(p.move_focus(Side::Right));
        assert_eq!(p.focus(), e);
    }

    #[test]
    fn ratios_clamp_and_equalize_evens_out_rows() {
        let mut p = Panes::new('a');
        let a = p.focus();
        let b = p.split(a, Side::Right, 'b');
        let c = p.split(b, Side::Right, 'c');
        // a 50%, b 25%, c 25%.
        assert_eq!(rect_of(&p, a).width(), 50.0);
        p.set_ratio(&[], 2.0);
        assert_eq!(rect_of(&p, a).width(), 95.0);
        p.set_ratio(&[true, false, true], 0.3); // not a split: ignored
        p.equalize();
        for id in [a, b, c] {
            assert!((rect_of(&p, id).width() - 100.0 / 3.0).abs() < 0.01);
        }
        // A column inside a row counts once across.
        let d = p.split(c, Side::Down, 'd');
        p.equalize();
        assert!((rect_of(&p, d).width() - 100.0 / 3.0).abs() < 0.01);
        assert_eq!(rect_of(&p, d).height(), 50.0);
    }

    #[test]
    fn dividers_have_paths_to_their_splits() {
        let (mut p, _) = grid();
        let d = p.dividers(area(), 2.0);
        let paths: Vec<_> = d.iter().map(|d| (d.path.clone(), d.layout)).collect();
        assert_eq!(
            paths,
            [
                (vec![], Layout::Column),
                (vec![false], Layout::Row),
                (vec![true], Layout::Row),
            ]
        );
        p.set_ratio(&d[2].path, 0.25);
        let r = p.rects(area(), 0.0);
        assert_eq!(r[2].1.width(), 25.0); // c
        assert_eq!(r[0].1.width(), 50.0); // a, in the other row, unchanged
    }

    #[test]
    fn zoom_shows_one_pane_and_keeps_the_sizes() {
        let (mut p, [a, b, ..]) = grid();
        p.set_ratio(&[false], 0.3);
        let before = p.rects(area(), 2.0);
        p.set_focus(b);
        assert!(p.toggle_zoom());
        assert_eq!(p.rects(area(), 2.0), [(b, area())]);
        assert!(p.dividers(area(), 2.0).is_empty());
        // The focus moves within the zoom.
        assert!(p.move_focus(Side::Left));
        assert_eq!(p.rects(area(), 2.0), [(a, area())]);
        assert!(p.toggle_zoom());
        assert_eq!(p.rects(area(), 2.0), before);

        // Splitting or closing the zoomed pane shows all panes again.
        p.toggle_zoom();
        p.split(a, Side::Down, 'x');
        assert_eq!(p.zoomed(), None);
        p.toggle_zoom();
        let x = p.focus();
        p.close(x);
        assert_eq!(p.zoomed(), None);

        let mut one = Panes::new('z');
        assert!(!one.toggle_zoom());
        assert_eq!(one.zoomed(), None);
    }

    #[test]
    fn a_layout_survives_saving_and_restoring() {
        let (mut p, [_, b, ..]) = grid();
        p.set_ratio(&[false], 0.3);
        p.set_focus(b);
        let (tree, focus) = p.to_tree(|_, n| n.to_string());
        assert_eq!(focus, 1);
        let text = toml::to_string(&tree).unwrap();
        let back: Tree<String> = toml::from_str(&text).unwrap();
        assert_eq!(back, tree);
        let q = Panes::from_tree(back.map(&mut |s| s.chars().next().unwrap()), focus);
        assert_eq!((names(&q), focused(&q)), ("abcd".into(), 'b'));
        let sizes = |p: &Panes<char>| {
            p.rects(area(), 4.0)
                .into_iter()
                .map(|(_, r)| r)
                .collect::<Vec<_>>()
        };
        assert_eq!(sizes(&q), sizes(&p));
        // A hand-edited file can't break the layout.
        let wild = Tree::Split {
            layout: Layout::Row,
            ratio: f32::NAN,
            a: Box::new(Tree::Pane('x')),
            b: Box::new(Tree::Pane('y')),
        };
        let w = Panes::from_tree(wild, 7);
        assert_eq!((names(&w), focused(&w)), ("xy".into(), 'x'));
        assert_eq!(rect_of(&w, w.ids()[0]).width(), 50.0);
    }

    #[test]
    fn iteration_and_lookup() {
        let (mut p, [a, b, c, d]) = grid();
        // Opened order: a, c, b, d; screen order: a, b, c, d.
        assert_eq!(p.iter().map(|(_, n)| *n).collect::<String>(), "acbd");
        assert_eq!(p.ids(), [a, b, c, d]);
        for (_, n) in p.iter_mut() {
            *n = n.to_ascii_uppercase();
        }
        assert_eq!(p.get(c), Some(&'C'));
        *p.focused_mut() = 'z';
        assert_eq!(p.get(d), Some(&'z'));
        assert!(p.contains(b) && !p.contains(PaneId(u64::MAX)));
    }
}
