use std::time::Duration;

use iced::advanced::{
    Clipboard, Layout, Renderer as _, Shell, Widget, layout, renderer,
    widget::{Tree, tree},
};
use iced::time::Instant;
use iced::widget::{
    button, column, container, keyed_column, mouse_area, pin, responsive, row, space, stack,
};
use iced::{
    Alignment, Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, border, mouse,
    window,
};

use super::{
    tabs, terminal,
    tree_menu::{self, MenuItem},
};
use crate::Message;
use crate::icons::{Icon, project_logo};
use crate::model::{Divider, Edge, PaneAction, PaneMenu, Regions, TAB_HEIGHT, TabGroup, Workspace};
use crate::style::{interface_text, quiet, surface};

const MENU_WIDTH: f32 = 210.0;
pub(super) const GROUP_BUTTON_WIDTH: f32 = 62.0;

pub(super) fn group_button(state: &Workspace, group: usize) -> Element<'static, Message> {
    let colors = state.appearance.colors();
    let color = if state.pane_chooser.is_some_and(|menu| menu.group == group) {
        colors.focus
    } else {
        colors.ink
    };
    let caption = row![
        interface_text("Group").size(12).color(color),
        Icon::Down.draw(color).width(9).height(9)
    ]
    .align_y(Alignment::Center)
    .spacing(4);
    button(container(caption).center_x(GROUP_BUTTON_WIDTH).center_y(33))
        .padding(0)
        .style(quiet)
        .on_press(Message::Pane(group, PaneAction::Choose))
        .into()
}

pub(super) fn chooser(state: &Workspace, menu: PaneMenu) -> Element<'static, Message> {
    let group = menu.group;
    let Some(bounds) = state.group_bounds(group) else {
        return space().into();
    };
    let mut items = Vec::new();
    let mut item = |icon, label, action, enabled: bool| {
        items.push(MenuItem {
            icon,
            label,
            danger: false,
            action: enabled.then_some(Message::Pane(group, action)),
        });
    };
    let current = state.tab_group(group).and_then(TabGroup::current);
    for (icon, label, edge) in [
        (Icon::SplitRight, "Split group right", Edge::Right),
        (Icon::SplitDown, "Split group down", Edge::Bottom),
    ] {
        item(
            icon,
            label,
            PaneAction::SplitGroup(edge),
            state.can_split_group(group, edge),
        );
    }
    let split = state.tab_groups.len() > 1;
    if state.group_zoomed {
        item(Icon::Restore, "Restore groups", PaneAction::ZoomGroup, true);
    } else {
        item(
            Icon::Maximize,
            "Maximize group",
            PaneAction::ZoomGroup,
            split,
        );
    }
    item(
        Icon::Crosshair,
        "Balance groups",
        PaneAction::Equalize,
        split && !state.group_zoomed,
    );
    if current.is_some() {
        item(
            Icon::Move,
            "Merge with neighbor",
            PaneAction::MergeGroup,
            split,
        );
    } else {
        item(
            Icon::Close,
            "Close empty group",
            PaneAction::MergeGroup,
            split,
        );
    }
    tree_menu::context_menu(
        menu.position.unwrap_or_else(|| {
            Point::new(bounds.x + bounds.width - MENU_WIDTH, bounds.y + TAB_HEIGHT)
        }),
        items,
        Message::Pane(group, PaneAction::Cancel),
        MENU_WIDTH as u32,
        state.appearance.colors(),
    )
}

pub(super) fn grid(state: &Workspace) -> Element<'_, Message> {
    responsive(move |size| {
        let regions = state.group_regions(Rectangle::new(Point::ORIGIN, size));
        let mut layers = stack![space().width(Length::Fill).height(Length::Fill)];
        let colors = state.appearance.colors();
        for &(group_id, rect) in &regions.panes {
            let group = state.tab_group(group_id).unwrap();
            let bar = container(keyed_column![(
                group_id,
                tabs::tab_bar(state, group, super::tab_width(state, rect.width))
            )])
            .width(rect.width)
            .height(TAB_HEIGHT.min(rect.height))
            .clip(true);
            layers = layers.push(
                pin(bar)
                    .x(rect.x)
                    .y(rect.y)
                    .width(Length::Fill)
                    .height(Length::Fill),
            );
            let body = Rectangle {
                y: rect.y + TAB_HEIGHT,
                height: (rect.height - TAB_HEIGHT).max(0.0),
                ..rect
            };
            if let Some(id) = group.selected {
                let content = terminal(state, id, body.width);
                let pane = container(keyed_column![(id, content)].height(Length::Fill))
                    .width(body.width)
                    .height(body.height)
                    .clip(true);
                layers = layers.push(
                    pin(pane)
                        .x(body.x)
                        .y(body.y)
                        .width(Length::Fill)
                        .height(Length::Fill),
                );
            } else {
                let multiple = state.tab_groups.len() > 1;
                let focused = state.active_group == group_id;
                let (heading, hint) = if multiple {
                    let title = format!("Group {}", state.group_label(group_id));
                    let color = if focused { colors.accent } else { colors.tool };
                    (
                        column![
                            Icon::Terminal.draw(color).width(24).height(24),
                            interface_text(title).color(colors.ink),
                        ],
                        "Select a connection or drop a tab here",
                    )
                } else {
                    let title = row![
                        project_logo(),
                        interface_text("RsTerminal").color(colors.ink),
                    ]
                    .align_y(Alignment::Center)
                    .spacing(4);
                    (
                        column![title],
                        "Double-click a connection to open a terminal",
                    )
                };
                let empty = heading
                    .push(interface_text(hint).size(12).color(colors.secondary))
                    .spacing(8)
                    .align_x(Alignment::Center);
                let pane = container(empty)
                    .center_x(body.width)
                    .center_y(body.height)
                    .clip(true)
                    .style(move |_| container::Style {
                        border: border::rounded(0).width(1).color(if focused && multiple {
                            colors.focus
                        } else {
                            colors.terminal
                        }),
                        ..surface(colors.terminal)
                    });
                let pane = mouse_area(pane)
                    .on_right_press(Message::Pane(group_id, PaneAction::ChooseAtCursor));
                layers = layers.push(
                    pin(pane)
                        .x(body.x)
                        .y(body.y)
                        .width(Length::Fill)
                        .height(Length::Fill),
                );
            }
        }
        layers.push(Element::new(Handles { state, regions })).into()
    })
    .into()
}

// A drop on the tab strip or center moves a live tab. Only the outer
// quarters of an occupied group create another split.
pub(super) fn drop_target(
    state: &Workspace,
    tab: usize,
    point: Point,
) -> Option<(Rectangle, Message)> {
    let (id, rect) = state
        .group_regions(state.pane_bounds)
        .panes
        .into_iter()
        .find(|(_, r)| r.contains(point))?;
    let group = state.tab_group(id)?;
    let y = point.y - rect.y - TAB_HEIGHT;
    let x = (point.x - rect.x) / rect.width;
    let y = y / (rect.height - TAB_HEIGHT).max(1.0);
    if group.tabs.is_empty()
        || y < 0.0
        || ((0.25..=0.75).contains(&x) && (0.25..=0.75).contains(&y))
    {
        return (!group.contains(tab))
            .then_some((rect, Message::Pane(id, PaneAction::MoveTab(tab, None))));
    }
    let edge = Edge::nearest(
        point,
        Rectangle {
            y: rect.y + TAB_HEIGHT,
            height: rect.height - TAB_HEIGHT,
            ..rect
        },
    );
    if !state.can_split_group(id, edge) {
        return None;
    }
    let mut preview = rect;
    if edge.across() {
        preview.width /= 2.0;
        if !edge.before() {
            preview.x += preview.width;
        }
    } else {
        preview.height /= 2.0;
        if !edge.before() {
            preview.y += preview.height;
        }
    }
    Some((
        preview,
        Message::Pane(id, PaneAction::MoveTab(tab, Some(edge))),
    ))
}

struct Handles<'a> {
    state: &'a Workspace,
    regions: Regions,
}

#[derive(Default)]
struct Pointer {
    resize: Option<(Divider, Instant)>,
    last_click: Option<(uuid::Uuid, Instant, Point)>,
}

impl Handles<'_> {
    fn divider(&self, point: Point) -> Option<Divider> {
        self.regions.dividers.iter().copied().find(|d| {
            let mut rect = d.line;
            if d.across {
                rect.x -= 3.0;
                rect.width += 6.0;
            } else {
                rect.y -= 3.0;
                rect.height += 6.0;
            }
            rect.contains(point)
        })
    }

    fn focus_at(&self, point: Point) -> Option<Message> {
        let &(group, _) = self.regions.panes.iter().find(|(_, r)| r.contains(point))?;
        (self.state.active_group != group).then_some(Message::Pane(group, PaneAction::Focus))
    }
}

impl Widget<Message, Theme, Renderer> for Handles<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Pointer>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(Pointer::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(limits.max())
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        let pointer = tree.state.downcast_mut::<Pointer>();
        let bounds = layout.bounds();
        if self.state.pane_bounds != bounds {
            shell.publish(Message::PaneBounds(bounds));
        }
        let local = |p: Point| Point::new(p.x - bounds.x, p.y - bounds.y);
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(pos) = cursor.position_over(bounds) else {
                    return;
                };
                let point = local(pos);
                if let Some(d) = self.divider(point) {
                    let now = Instant::now();
                    if pointer.last_click.take().is_some_and(|(id, time, at)| {
                        id == d.id
                            && now.duration_since(time) < Duration::from_millis(400)
                            && point.distance(at) < 5.0
                    }) {
                        shell.publish(Message::ResizePanes(d.id, 0.5));
                    } else {
                        pointer.last_click = Some((d.id, now, point));
                        pointer.resize = Some((d, now));
                    }
                    shell.capture_event();
                    return;
                }
                if let Some(message) = self.focus_at(point) {
                    shell.publish(message);
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) => {
                if let Some(point) = cursor.position_in(bounds)
                    && let Some(message) = self.focus_at(point)
                {
                    shell.publish(message);
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some((divider, last)) = &mut pointer.resize {
                    // Coalesce expensive PTY reflows and always flush the release position.
                    let now = Instant::now();
                    if now.duration_since(*last) >= Duration::from_millis(32) {
                        shell.publish(Message::ResizePanes(
                            divider.id,
                            divider.ratio(local(*position)),
                        ));
                        *last = now;
                    }
                    shell.capture_event();
                }
                if self.state.drag_tab.is_some() {
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some((d, _)) = pointer.resize.take() {
                    if let Some(pos) = cursor.land().position() {
                        shell.publish(Message::ResizePanes(d.id, d.ratio(local(pos))));
                    }
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorLeft) | Event::Window(window::Event::Unfocused) => {
                *pointer = Pointer::default();
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
        _: &Renderer,
    ) -> mouse::Interaction {
        let p = tree.state.downcast_ref::<Pointer>();
        let point = cursor.position_in(layout.bounds());
        if let Some(d) = p.resize.map(|(d, _)| d).or_else(|| self.divider(point?)) {
            if d.across {
                mouse::Interaction::ResizingHorizontally
            } else {
                mouse::Interaction::ResizingVertically
            }
        } else if self.state.drag_tab.is_some() {
            mouse::Interaction::Grabbing
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
    ) {
        let pointer = tree.state.downcast_ref::<Pointer>();
        let colors = self.state.appearance.colors();
        let bounds = layout.bounds();
        let hovered = cursor.position_in(bounds).and_then(|pos| self.divider(pos));
        for d in &self.regions.dividers {
            let mut line = d.line;
            line.x += bounds.x;
            line.y += bounds.y;
            let highlighted = hovered.is_some_and(|h| h.id == d.id)
                || pointer.resize.is_some_and(|(h, _)| h.id == d.id);
            renderer.fill_quad(
                renderer::Quad {
                    bounds: line,
                    ..renderer::Quad::default()
                },
                if highlighted {
                    colors.focus
                } else {
                    colors.rule
                },
            );
        }
        if let Some(source) = self.state.drag_tab
            && let Some(pos) = cursor.land().position()
            && let Some((area, _)) = drop_target(self.state, source, pos)
        {
            renderer.fill_quad(
                renderer::Quad {
                    bounds: area,
                    border: border::rounded(1).width(2).color(colors.accent),
                    ..renderer::Quad::default()
                },
                colors.accent.scale_alpha(0.18),
            );
        }
    }
}
