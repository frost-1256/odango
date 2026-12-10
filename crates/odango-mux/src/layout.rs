//! Tabs and split-pane layout: pure geometry, no terminals or GPU.
//!
//! A tab is a binary tree: leaves are panes, inner nodes split their area
//! side by side or top / bottom at a ratio. Pane areas are whole pixels and
//! separated by a gap (where the window draws a divider line).

use crate::PaneId;

/// Rectangle in window pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// How a split arranges its two halves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    /// Side by side: first on the left.
    Columns,
    /// Stacked: first on top.
    Rows,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug)]
enum Node {
    Pane(PaneId),
    Split {
        split: Split,
        /// Share of the first child, 0..1.
        ratio: f32,
        first: Box<Node>,
        second: Box<Node>,
    },
}

/// The smallest share a split gives either side when resized.
const MIN_RATIO: f32 = 0.1;

impl Node {
    fn panes(&self, out: &mut Vec<PaneId>) {
        match self {
            Node::Pane(id) => out.push(*id),
            Node::Split { first, second, .. } => {
                first.panes(out);
                second.panes(out);
            }
        }
    }

    fn contains(&self, pane: PaneId) -> bool {
        match self {
            Node::Pane(id) => *id == pane,
            Node::Split { first, second, .. } => first.contains(pane) || second.contains(pane),
        }
    }

    fn first_pane(&self) -> PaneId {
        match self {
            Node::Pane(id) => *id,
            Node::Split { first, .. } => first.first_pane(),
        }
    }

    /// Areas of the two children of a split of `area`.
    fn halves(split: Split, ratio: f32, area: Rect, gap: f32) -> (Rect, Rect) {
        match split {
            Split::Columns => {
                let w1 = ((area.w - gap) * ratio).round().max(0.0);
                let w2 = (area.w - gap - w1).max(0.0);
                (
                    Rect { w: w1, ..area },
                    Rect {
                        x: area.x + w1 + gap,
                        w: w2,
                        ..area
                    },
                )
            }
            Split::Rows => {
                let h1 = ((area.h - gap) * ratio).round().max(0.0);
                let h2 = (area.h - gap - h1).max(0.0);
                (
                    Rect { h: h1, ..area },
                    Rect {
                        y: area.y + h1 + gap,
                        h: h2,
                        ..area
                    },
                )
            }
        }
    }

    fn layout(&self, area: Rect, gap: f32, panes: &mut Vec<(PaneId, Rect)>, gaps: &mut Vec<Rect>) {
        match self {
            Node::Pane(id) => panes.push((*id, area)),
            Node::Split {
                split,
                ratio,
                first,
                second,
            } => {
                let (a, b) = Node::halves(*split, *ratio, area, gap);
                gaps.push(match split {
                    Split::Columns => Rect {
                        x: a.x + a.w,
                        w: gap,
                        ..area
                    },
                    Split::Rows => Rect {
                        y: a.y + a.h,
                        h: gap,
                        ..area
                    },
                });
                first.layout(a, gap, panes, gaps);
                second.layout(b, gap, panes, gaps);
            }
        }
    }

    /// Replace the leaf `target` with a split of it and `new`.
    fn split(&mut self, target: PaneId, split: Split, new: PaneId) -> bool {
        match self {
            Node::Pane(id) if *id == target => {
                let old = std::mem::replace(self, Node::Pane(0));
                *self = Node::Split {
                    split,
                    ratio: 0.5,
                    first: Box::new(old),
                    second: Box::new(Node::Pane(new)),
                };
                true
            }
            Node::Pane(_) => false,
            Node::Split { first, second, .. } => {
                first.split(target, split, new) || second.split(target, split, new)
            }
        }
    }

    /// Remove the leaf `pane`; its sibling takes the parent's place.
    /// Returns the sibling's first pane (the natural next focus).
    fn remove(&mut self, pane: PaneId) -> Option<PaneId> {
        let Node::Split { first, second, .. } = self else {
            return None;
        };
        let keep = if matches!(**first, Node::Pane(id) if id == pane) {
            Some(std::mem::replace(&mut **second, Node::Pane(0)))
        } else if matches!(**second, Node::Pane(id) if id == pane) {
            Some(std::mem::replace(&mut **first, Node::Pane(0)))
        } else {
            None
        };
        match keep {
            Some(node) => {
                let next = node.first_pane();
                *self = node;
                Some(next)
            }
            None => first.remove(pane).or_else(|| second.remove(pane)),
        }
    }

    /// Move the nearest split around `pane` that `dir` can move by `delta`
    /// (a fraction of that split's size). Returns whether one was found.
    fn resize(&mut self, pane: PaneId, dir: Direction, area: Rect, gap: f32, px: f32) -> bool {
        let Node::Split {
            split,
            ratio,
            first,
            second,
        } = self
        else {
            return false;
        };
        let (a, b) = Node::halves(*split, *ratio, area, gap);
        let in_first = first.contains(pane);
        // Deeper splits are closer to the pane: try them first.
        let found = if in_first {
            first.resize(pane, dir, a, gap, px)
        } else {
            second.resize(pane, dir, b, gap, px)
        };
        if found {
            return true;
        }
        let matches = matches!(
            (*split, dir),
            (Split::Columns, Direction::Left | Direction::Right)
                | (Split::Rows, Direction::Up | Direction::Down)
        );
        if !matches {
            return false;
        }
        // The divider moves in `dir`, whichever side the pane is on.
        let size = match split {
            Split::Columns => area.w - gap,
            Split::Rows => area.h - gap,
        };
        if size <= 0.0 {
            return false;
        }
        let sign = match dir {
            Direction::Right | Direction::Down => 1.0,
            Direction::Left | Direction::Up => -1.0,
        };
        *ratio = (*ratio + sign * px / size).clamp(MIN_RATIO, 1.0 - MIN_RATIO);
        true
    }

    /// Divider `index` in layout order (see [`Node::layout`]); for dragging.
    fn divider_mut(&mut self, index: &mut usize) -> Option<(&mut f32, Split)> {
        let Node::Split {
            split,
            ratio,
            first,
            second,
        } = self
        else {
            return None;
        };
        if *index == 0 {
            return Some((ratio, *split));
        }
        *index -= 1;
        if let Some(found) = first.divider_mut(index) {
            return Some(found);
        }
        second.divider_mut(index)
    }

    /// The area of the split owning divider `index`, in layout order.
    fn divider_area(&self, area: Rect, gap: f32, index: &mut usize) -> Option<Rect> {
        let Node::Split {
            split,
            ratio,
            first,
            second,
        } = self
        else {
            return None;
        };
        if *index == 0 {
            return Some(area);
        }
        *index -= 1;
        let (a, b) = Node::halves(*split, *ratio, area, gap);
        first
            .divider_area(a, gap, index)
            .or_else(|| second.divider_area(b, gap, index))
    }
}

pub type TabId = u32;

impl Node {
    fn encode(&self, out: &mut String) {
        match self {
            Node::Pane(id) => out.push_str(&format!(" p{id}")),
            Node::Split {
                split,
                ratio,
                first,
                second,
            } => {
                let c = match split {
                    Split::Columns => 'c',
                    Split::Rows => 'r',
                };
                out.push_str(&format!(" {c}{ratio}"));
                first.encode(out);
                second.encode(out);
            }
        }
    }

    fn decode<'a>(tokens: &mut impl Iterator<Item = &'a str>, depth: usize) -> Option<Node> {
        if depth > 64 {
            return None;
        }
        let t = tokens.next()?;
        let (kind, rest) = t.split_at(1);
        Some(match kind {
            "p" => Node::Pane(rest.parse().ok()?),
            "c" | "r" => Node::Split {
                split: if kind == "c" {
                    Split::Columns
                } else {
                    Split::Rows
                },
                ratio: rest
                    .parse::<f32>()
                    .ok()
                    .filter(|r| (0.0..=1.0).contains(r))?,
                first: Box::new(Node::decode(tokens, depth + 1)?),
                second: Box::new(Node::decode(tokens, depth + 1)?),
            },
            _ => return None,
        })
    }
}

/// Tabs (and which one is active) as text, for the session server: one
/// line per tab, `id active zoomed tree`, the tree in prefix order
/// (`c0.5 p1 r0.5 p2 p3` = pane 1 left of 2 over 3).
pub fn encode(tabs: &[Tab], active: usize) -> Vec<u8> {
    let mut out = format!("active {active}\n");
    for t in tabs {
        out.push_str(&format!("{} {} {}", t.id, t.active, t.zoomed as u8));
        t.root.encode(&mut out);
        out.push('\n');
    }
    out.into_bytes()
}

/// The inverse of [`encode`]; `None` for malformed input.
pub fn decode(bytes: &[u8]) -> Option<(Vec<Tab>, usize)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines();
    let active = lines.next()?.strip_prefix("active ")?.parse().ok()?;
    let mut tabs = Vec::new();
    for line in lines {
        let mut tokens = line.split_ascii_whitespace();
        let id = tokens.next()?.parse().ok()?;
        let active_pane = tokens.next()?.parse().ok()?;
        let zoomed = tokens.next()? == "1";
        let root = Node::decode(&mut tokens, 0)?;
        if tokens.next().is_some() || !root.contains(active_pane) {
            return None;
        }
        tabs.push(Tab {
            id,
            root,
            active: active_pane,
            zoomed,
        });
    }
    Some((tabs, active))
}

/// One tab: a tree of panes, one of them active.
#[derive(Debug)]
pub struct Tab {
    pub id: TabId,
    root: Node,
    active: PaneId,
    /// The active pane fills the tab.
    zoomed: bool,
}

impl Tab {
    pub fn new(id: TabId, pane: PaneId) -> Self {
        Self {
            id,
            root: Node::Pane(pane),
            active: pane,
            zoomed: false,
        }
    }

    pub fn active(&self) -> PaneId {
        self.active
    }

    pub fn set_active(&mut self, pane: PaneId) {
        if self.root.contains(pane) {
            self.active = pane;
        }
    }

    pub fn contains(&self, pane: PaneId) -> bool {
        self.root.contains(pane)
    }

    pub fn panes(&self) -> Vec<PaneId> {
        let mut v = Vec::new();
        self.root.panes(&mut v);
        v
    }

    pub fn is_zoomed(&self) -> bool {
        self.zoomed
    }

    pub fn toggle_zoom(&mut self) {
        // Zooming a lone pane would change nothing.
        self.zoomed = !self.zoomed && matches!(self.root, Node::Split { .. });
    }

    /// Where each visible pane goes in `area`, and the gaps between them.
    pub fn layout(&self, area: Rect, gap: f32) -> (Vec<(PaneId, Rect)>, Vec<Rect>) {
        if self.zoomed {
            return (vec![(self.active, area)], Vec::new());
        }
        let (mut panes, mut gaps) = (Vec::new(), Vec::new());
        self.root.layout(area, gap, &mut panes, &mut gaps);
        (panes, gaps)
    }

    /// Split the active pane, putting `new` right of / below it, and focus it.
    pub fn split(&mut self, split: Split, new: PaneId) {
        if self.root.split(self.active, split, new) {
            self.active = new;
            self.zoomed = false;
        }
    }

    /// Remove `pane`. Returns `true` if the tab is now empty.
    pub fn remove(&mut self, pane: PaneId) -> bool {
        if matches!(self.root, Node::Pane(id) if id == pane) {
            return true;
        }
        if let Some(next) = self.root.remove(pane)
            && self.active == pane
        {
            self.active = next;
        }
        self.zoomed = false;
        false
    }

    /// The pane next to the active one in `dir`: among panes on that side
    /// that overlap it, the nearest, then the one overlapping it most.
    pub fn neighbor(&self, dir: Direction, area: Rect, gap: f32) -> Option<PaneId> {
        if self.zoomed {
            return None;
        }
        let (panes, _) = self.layout(area, gap);
        let from = panes.iter().find(|(id, _)| *id == self.active)?.1;
        let overlap = |a0: f32, a1: f32, b0: f32, b1: f32| (a1.min(b1) - a0.max(b0)).max(0.0);
        panes
            .iter()
            .filter(|(id, _)| *id != self.active)
            .filter_map(|&(id, r)| {
                let (dist, shared) = match dir {
                    Direction::Left => (
                        from.x - (r.x + r.w),
                        overlap(from.y, from.y + from.h, r.y, r.y + r.h),
                    ),
                    Direction::Right => (
                        r.x - (from.x + from.w),
                        overlap(from.y, from.y + from.h, r.y, r.y + r.h),
                    ),
                    Direction::Up => (
                        from.y - (r.y + r.h),
                        overlap(from.x, from.x + from.w, r.x, r.x + r.w),
                    ),
                    Direction::Down => (
                        r.y - (from.y + from.h),
                        overlap(from.x, from.x + from.w, r.x, r.x + r.w),
                    ),
                };
                (dist >= 0.0 && shared > 0.0).then_some((id, dist, shared))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1).then(b.2.total_cmp(&a.2)))
            .map(|(id, ..)| id)
    }

    /// Move the divider next to the active pane by `px` pixels in `dir`.
    pub fn resize(&mut self, dir: Direction, px: f32, area: Rect, gap: f32) {
        if !self.zoomed {
            self.root.resize(self.active, dir, area, gap, px);
        }
    }

    /// The pane under a window position.
    pub fn pane_at(&self, x: f32, y: f32, area: Rect, gap: f32) -> Option<PaneId> {
        let (panes, _) = self.layout(area, gap);
        panes
            .into_iter()
            .find(|(_, r)| r.contains(x, y))
            .map(|(id, _)| id)
    }

    /// The divider (gap) under a window position, as an index for
    /// [`Tab::drag_divider`].
    pub fn divider_at(&self, x: f32, y: f32, area: Rect, gap: f32) -> Option<usize> {
        let (_, gaps) = self.layout(area, gap);
        gaps.iter().position(|g| g.contains(x, y))
    }

    /// Move divider `index` so it sits at window position (`x`, `y`).
    pub fn drag_divider(&mut self, index: usize, x: f32, y: f32, area: Rect, gap: f32) {
        let Some(split_area) = self.root.divider_area(area, gap, &mut index.clone()) else {
            return;
        };
        let Some((ratio, split)) = self.root.divider_mut(&mut index.clone()) else {
            return;
        };
        let (pos, start, size) = match split {
            Split::Columns => (x, split_area.x, split_area.w - gap),
            Split::Rows => (y, split_area.y, split_area.h - gap),
        };
        if size > 0.0 {
            *ratio = ((pos - gap / 2.0 - start) / size).clamp(MIN_RATIO, 1.0 - MIN_RATIO);
        }
    }

    /// Divider orientation, for the mouse cursor.
    pub fn divider_split(&mut self, index: usize) -> Option<Split> {
        self.root.divider_mut(&mut index.clone()).map(|(_, s)| s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 101.0,
        h: 51.0,
    };

    #[test]
    fn split_layout_and_gaps() {
        let mut t = Tab::new(1, 1);
        t.split(Split::Columns, 2);
        assert_eq!(t.active(), 2);
        let (panes, gaps) = t.layout(AREA, 1.0);
        assert_eq!(
            panes[0],
            (
                1,
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 50.0,
                    h: 51.0
                }
            )
        );
        assert_eq!(
            panes[1],
            (
                2,
                Rect {
                    x: 51.0,
                    y: 0.0,
                    w: 50.0,
                    h: 51.0
                }
            )
        );
        assert_eq!(
            gaps,
            vec![Rect {
                x: 50.0,
                y: 0.0,
                w: 1.0,
                h: 51.0
            }]
        );

        t.split(Split::Rows, 3);
        let (panes, gaps) = t.layout(AREA, 1.0);
        assert_eq!(panes.len(), 3);
        assert_eq!(
            panes[1].1,
            Rect {
                x: 51.0,
                y: 0.0,
                w: 50.0,
                h: 25.0
            }
        );
        assert_eq!(
            panes[2].1,
            Rect {
                x: 51.0,
                y: 26.0,
                w: 50.0,
                h: 25.0
            }
        );
        assert_eq!(gaps.len(), 2);
    }

    #[test]
    fn neighbors() {
        // 1 | 2
        //   | 3
        let mut t = Tab::new(1, 1);
        t.split(Split::Columns, 2);
        t.split(Split::Rows, 3);
        assert_eq!(t.neighbor(Direction::Up, AREA, 1.0), Some(2));
        assert_eq!(t.neighbor(Direction::Left, AREA, 1.0), Some(1));
        assert_eq!(t.neighbor(Direction::Right, AREA, 1.0), None);
        t.set_active(1);
        // Both 2 and 3 are right of 1 at the same distance and overlap
        // equally; the first in layout order wins.
        assert_eq!(t.neighbor(Direction::Right, AREA, 1.0), Some(2));
    }

    #[test]
    fn remove_collapses_and_moves_focus() {
        let mut t = Tab::new(1, 1);
        t.split(Split::Columns, 2);
        t.split(Split::Rows, 3);
        assert!(!t.remove(3));
        assert_eq!(t.active(), 2);
        assert_eq!(t.panes(), vec![1, 2]);
        let (panes, _) = t.layout(AREA, 1.0);
        assert_eq!(panes[1].1.h, 51.0);
        assert!(!t.remove(1));
        assert_eq!(t.panes(), vec![2]);
        assert!(t.remove(2));
    }

    #[test]
    fn resize_moves_the_nearest_matching_divider() {
        let mut t = Tab::new(1, 1);
        t.split(Split::Columns, 2);
        t.split(Split::Rows, 3);
        // Pane 3 is in the right column, bottom half: Left moves the column divider.
        t.resize(Direction::Left, 10.0, AREA, 1.0);
        let (panes, _) = t.layout(AREA, 1.0);
        assert_eq!(panes[0].1.w, 40.0);
        // Up moves the row divider within the right column.
        t.resize(Direction::Up, 5.0, AREA, 1.0);
        let (panes, _) = t.layout(AREA, 1.0);
        assert_eq!(panes[1].1.h, 20.0);
        // Never below the minimum share.
        t.resize(Direction::Left, 1000.0, AREA, 1.0);
        let (panes, _) = t.layout(AREA, 1.0);
        assert_eq!(panes[0].1.w, 10.0);
    }

    #[test]
    fn zoom_shows_only_the_active_pane() {
        let mut t = Tab::new(1, 1);
        t.toggle_zoom();
        assert!(!t.is_zoomed());
        t.split(Split::Columns, 2);
        t.toggle_zoom();
        let (panes, gaps) = t.layout(AREA, 1.0);
        assert_eq!(panes, vec![(2, AREA)]);
        assert!(gaps.is_empty());
        assert_eq!(t.neighbor(Direction::Left, AREA, 1.0), None);
    }

    #[test]
    fn hit_testing_and_dragging() {
        let mut t = Tab::new(1, 1);
        t.split(Split::Columns, 2);
        assert_eq!(t.pane_at(10.0, 10.0, AREA, 1.0), Some(1));
        assert_eq!(t.pane_at(60.0, 10.0, AREA, 1.0), Some(2));
        assert_eq!(t.pane_at(50.5, 10.0, AREA, 1.0), None);
        assert_eq!(t.divider_at(50.5, 10.0, AREA, 1.0), Some(0));
        t.drag_divider(0, 30.5, 10.0, AREA, 1.0);
        let (panes, _) = t.layout(AREA, 1.0);
        assert_eq!(panes[0].1.w, 30.0);
    }

    #[test]
    fn layouts_encode_as_text() {
        let mut t = Tab::new(4, 1);
        t.split(Split::Columns, 2);
        t.split(Split::Rows, 3);
        t.toggle_zoom();
        let tabs = vec![t, Tab::new(5, 9)];
        let bytes = encode(&tabs, 1);
        assert_eq!(
            std::str::from_utf8(&bytes).unwrap(),
            "active 1\n4 3 1 c0.5 p1 r0.5 p2 p3\n5 9 0 p9\n"
        );
        let (back, active) = decode(&bytes).unwrap();
        assert_eq!(active, 1);
        assert_eq!(encode(&back, active), bytes);
        assert!(decode(b"active 0\n1 7 0 p1\n").is_none()); // active pane not in tab
        assert!(decode(b"active 0\n1 1 0 c0.5 p1\n").is_none());
    }
}
