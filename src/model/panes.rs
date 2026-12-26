use iced::{Point, Rectangle, Size, Task};
use uuid::Uuid;

use super::{TabGroup, Workspace};
use crate::Message;

pub(crate) const TAB_HEIGHT: f32 = 35.0;
const GAP: f32 = 3.0;
const MIN_GROUP: Size = Size::new(248.0, 144.0 + TAB_HEIGHT);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub fn across(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    pub fn before(self) -> bool {
        matches!(self, Self::Left | Self::Top)
    }

    pub fn nearest(point: Point, rect: Rectangle) -> Self {
        let x = (point.x - rect.x) / rect.width;
        let y = (point.y - rect.y) / rect.height;
        if x.min(1.0 - x) < y.min(1.0 - y) {
            if x < 0.5 { Self::Left } else { Self::Right }
        } else if y < 0.5 {
            Self::Top
        } else {
            Self::Bottom
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum PaneAction {
    Focus,
    SplitGroup(Edge),
    MoveTab(usize, Option<Edge>),
    ZoomGroup,
    MergeGroup,
    Equalize,
    Choose,
    ChooseAtCursor,
    Cancel,
}

#[derive(Clone, Copy)]
pub(crate) struct PaneMenu {
    pub group: usize,
    pub position: Option<Point>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PaneLayout {
    Leaf(usize),
    Split {
        #[serde(skip, default = "Uuid::new_v4")]
        id: Uuid,
        across: bool,
        ratio: f32,
        children: Box<[PaneLayout; 2]>,
    },
}

#[derive(Default)]
pub(crate) struct Regions {
    pub panes: Vec<(usize, Rectangle)>,
    pub dividers: Vec<Divider>,
}

#[derive(Clone, Copy)]
pub(crate) struct Divider {
    pub id: Uuid,
    pub across: bool,
    pub bounds: Rectangle,
    pub line: Rectangle,
    min: f32,
    max: f32,
}

impl Divider {
    pub fn ratio(self, point: Point) -> f32 {
        let (offset, length) = if self.across {
            (point.x - self.bounds.x, self.bounds.width)
        } else {
            (point.y - self.bounds.y, self.bounds.height)
        };
        ((offset - GAP / 2.0) / (length - GAP).max(1.0)).clamp(self.min, self.max)
    }
}

impl PaneLayout {
    fn first(&self) -> usize {
        match self {
            Self::Leaf(id) => *id,
            Self::Split { children, .. } => children[0].first(),
        }
    }

    fn leaf_mut(&mut self, id: usize) -> Option<&mut Self> {
        match self {
            Self::Leaf(pane) if *pane == id => Some(self),
            Self::Leaf(_) => None,
            Self::Split { children, .. } => children.iter_mut().find_map(|c| c.leaf_mut(id)),
        }
    }

    // The sibling takes over the whole parent. All other ratios stay unchanged.
    pub(super) fn remove(&mut self, id: usize) -> Option<usize> {
        let Self::Split { children, .. } = self else {
            return None;
        };
        for i in 0..2 {
            if matches!(&children[i], Self::Leaf(pane) if *pane == id) {
                let sibling = std::mem::replace(&mut children[1 - i], Self::Leaf(id));
                let next = sibling.first();
                *self = sibling;
                return Some(next);
            }
            if let Some(next) = children[i].remove(id) {
                return Some(next);
            }
        }
        None
    }

    fn insert(&mut self, id: usize, other: Self, edge: Edge) {
        let leaf = self.leaf_mut(id).expect("destination pane");
        let mut children = [Self::Leaf(id), other];
        if edge.before() {
            children.swap(0, 1);
        }
        *leaf = Self::Split {
            id: Uuid::new_v4(),
            across: edge.across(),
            ratio: 0.5,
            children: Box::new(children),
        };
    }

    pub fn resize(&mut self, divider: Uuid, value: f32) -> bool {
        if let Self::Split {
            id,
            ratio,
            children,
            ..
        } = self
        {
            if *id == divider {
                *ratio = value;
                return true;
            }
            return children.iter_mut().any(|c| c.resize(divider, value));
        }
        false
    }

    fn equalize(&mut self) -> usize {
        match self {
            Self::Leaf(_) => 1,
            Self::Split {
                children, ratio, ..
            } => {
                let first = children[0].equalize();
                let total = first + children[1].equalize();
                *ratio = first as f32 / total as f32;
                total
            }
        }
    }

    fn minimum(&self) -> Size {
        match self {
            Self::Leaf(_) => MIN_GROUP,
            Self::Split {
                across, children, ..
            } => {
                let a = children[0].minimum();
                let b = children[1].minimum();
                if *across {
                    Size::new(a.width + GAP + b.width, a.height.max(b.height))
                } else {
                    Size::new(a.width.max(b.width), a.height + GAP + b.height)
                }
            }
        }
    }

    fn regions(&self, bounds: Rectangle, zoomed: Option<usize>) -> Regions {
        let mut regions = Regions::default();
        if let Some(group) = zoomed {
            regions.panes.push((group, bounds));
        } else {
            self.arrange(bounds, &mut regions);
        }
        regions
    }

    fn arrange(&self, bounds: Rectangle, regions: &mut Regions) {
        match self {
            Self::Leaf(id) => regions.panes.push((*id, bounds)),
            Self::Split {
                id,
                across,
                ratio,
                children,
            } => {
                let extent = |size: Size| if *across { size.width } else { size.height };
                let room = (extent(bounds.size()) - GAP).max(0.0);
                let a = extent(children[0].minimum());
                let b = extent(children[1].minimum());
                // Shrinking a window must never drop a session or destroy its preferred ratio.
                let (min, max) = if room <= a + b {
                    (a / (a + b), a / (a + b))
                } else {
                    (a / room, ((room - b) / room).max(a / room))
                };
                let first = (room * ratio.clamp(min, max)).round().min(room);
                let mut left = bounds;
                let mut right = bounds;
                let mut line = bounds;
                if *across {
                    left.width = first;
                    line.x += first;
                    line.width = GAP;
                    right.x += first + GAP;
                    right.width = room - first;
                } else {
                    left.height = first;
                    line.y += first;
                    line.height = GAP;
                    right.y += first + GAP;
                    right.height = room - first;
                }
                regions.dividers.push(Divider {
                    id: *id,
                    across: *across,
                    bounds,
                    line,
                    min,
                    max,
                });
                children[0].arrange(left, regions);
                children[1].arrange(right, regions);
            }
        }
    }
}

impl Workspace {
    pub fn visible_sessions(&self) -> impl Iterator<Item = usize> + '_ {
        self.tab_groups
            .iter()
            .filter(|g| !self.group_zoomed || self.active_group == g.id)
            .filter_map(|g| g.selected)
    }

    pub fn pane_visible(&self, id: usize) -> bool {
        self.visible_sessions().any(|session| session == id)
    }

    pub fn pane_label(&self, id: usize) -> String {
        let target = self.sessions[&id].target;
        let index = self
            .sessions
            .iter()
            .filter(|(other, s)| **other < id && s.target == target)
            .count();
        let name = self.session_name(id);
        if index == 0 {
            name.to_owned()
        } else {
            format!("{name} #{}", index + 1)
        }
    }

    pub fn terminal_minimum(&self) -> Size {
        if self.group_zoomed {
            MIN_GROUP
        } else {
            self.group_layout.minimum()
        }
    }

    pub fn group_regions(&self, bounds: Rectangle) -> Regions {
        self.group_layout
            .regions(bounds, self.group_zoomed.then_some(self.active_group))
    }

    pub fn group_label(&self, group: usize) -> String {
        let index = self
            .tab_groups
            .iter()
            .position(|g| g.id == group)
            .unwrap_or(0);
        if index < 26 {
            ((b'A' + index as u8) as char).to_string()
        } else {
            (index + 1).to_string()
        }
    }

    pub fn group_bounds(&self, group: usize) -> Option<Rectangle> {
        self.group_regions(self.pane_bounds)
            .panes
            .into_iter()
            .find(|(id, _)| *id == group)
            .map(|(_, r)| r)
    }

    pub fn can_split_group(&self, group: usize, edge: Edge) -> bool {
        !self.group_zoomed
            && self.group_bounds(group).is_some_and(|r| {
                if edge.across() {
                    r.width >= MIN_GROUP.width * 2.0 + GAP
                } else {
                    r.height >= MIN_GROUP.height * 2.0 + GAP
                }
            })
    }

    fn split_group(&mut self, group: usize, edge: Edge) -> usize {
        let id = self.next_group_id;
        self.next_group_id += 1;
        self.group_layout.insert(group, PaneLayout::Leaf(id), edge);
        self.tab_groups.push(TabGroup::new(id));
        id
    }

    fn merge_group(&mut self, group: usize) {
        let Some(neighbor) = self.group_layout.remove(group) else {
            return;
        };
        let index = self.tab_groups.iter().position(|g| g.id == group).unwrap();
        let source = self.tab_groups.remove(index);
        let dest = self
            .tab_groups
            .iter_mut()
            .find(|g| g.id == neighbor)
            .unwrap();
        for tab in source.tabs {
            dest.append(tab);
        }
        self.group_zoomed = false;
        self.active_group = neighbor;
        let selected = source.selected.or(dest.selected);
        self.activate(selected);
    }

    fn move_tab(&mut self, tab: usize, group: usize, edge: Option<Edge>) {
        if edge.is_some_and(|e| !self.can_split_group(group, e)) {
            return;
        }
        let Some(source) = self.tab_groups.iter_mut().find(|g| g.contains(tab)) else {
            return;
        };
        if source.id == group && edge.is_none() {
            return;
        }
        let tab = source.remove(tab).unwrap();
        let id = tab.id;
        let destination = match edge {
            Some(edge) => self.split_group(group, edge),
            None => group,
        };
        self.tab_groups
            .iter_mut()
            .find(|g| g.id == destination)
            .unwrap()
            .append(tab);
        self.activate(Some(id));
    }

    pub fn pane_action(&mut self, group: usize, action: PaneAction) -> Task<Message> {
        self.pane_chooser = None;
        self.terminal_menu = None;
        let Some(dest) = self.tab_group(group) else {
            return Task::none();
        };
        let selected = dest.selected;
        match action {
            PaneAction::Choose | PaneAction::ChooseAtCursor => {
                self.pane_chooser = Some(PaneMenu {
                    group,
                    position: matches!(action, PaneAction::ChooseAtCursor)
                        .then_some(self.tree_click),
                });
                self.terminal_focused = false;
                self.dismiss_terminal_completion();
                return iced::widget::operation::focus(crate::TERMINAL_FOCUS);
            }
            PaneAction::SplitGroup(edge) => {
                if self.can_split_group(group, edge) {
                    self.active_group = self.split_group(group, edge);
                    self.activate(None);
                }
            }
            PaneAction::MoveTab(tab, edge) => self.move_tab(tab, group, edge),
            PaneAction::MergeGroup => self.merge_group(group),
            PaneAction::Focus | PaneAction::ZoomGroup | PaneAction::Equalize => {
                if matches!(action, PaneAction::ZoomGroup) && self.tab_groups.len() > 1 {
                    self.group_zoomed = !self.group_zoomed;
                }
                if matches!(action, PaneAction::Equalize) {
                    self.group_layout.equalize();
                }
                self.active_group = group;
                self.activate(selected);
                if matches!(action, PaneAction::Focus) {
                    return self.focus_terminal();
                }
            }
            PaneAction::Cancel => return self.focus_terminal(),
        }
        self.focus_selected_tab()
    }
}
