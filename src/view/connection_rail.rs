use std::time::Duration;

use iced::advanced::{
    Clipboard, Layout, Shell, Widget, layout, overlay, renderer,
    widget::{Operation, Tree, tree},
};
use iced::widget::{
    button, column, container, keyed_column, mouse_area, opaque, pin, responsive, space, stack,
    tooltip,
};
use iced::{
    Color, Element, Event, Length, Rectangle, Renderer, Shadow, Size, Theme, Vector, border, mouse,
    window,
};
use uuid::Uuid;

use super::{
    ConnectionItem, ConnectionTree, SIDEBAR_RAIL_WIDTH, TREE_ICON_SIZE, clipped_text,
    connection_row, control, horizontal_rule, pane_scroll,
};
use crate::Message;
use crate::i18n::tr;
use crate::icons::Icon;
use crate::model::{
    FileAction, SessionTarget, SidebarGroup, SidebarGroupHover, TreeTarget, Workspace,
};
use crate::style::{interface_text, panel_closed, panel_open, quiet, selected, surface};

const ICON_BUTTON_WIDTH: u32 = 30;
const ICON_BUTTON_HEIGHT: u32 = 28;
const POPUP_WIDTH: f32 = 280.0;
const POPUP_MAX_HEIGHT: f32 = 360.0;
const POPUP_PADDING: f32 = 6.0;
const POPUP_HEADER_HEIGHT: f32 = 28.0;
const CONNECTION_ROW_HEIGHT: f32 = 36.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowKey {
    Group(SidebarGroup),
    Ssh(Uuid),
    #[cfg(windows)]
    Local(crate::local::Shell),
}

#[derive(Clone, Copy)]
enum RailConnection<'a> {
    Ssh(ConnectionItem<'a>),
    #[cfg(windows)]
    Local(crate::local::Shell, bool),
}

impl<'a> RailConnection<'a> {
    fn key(self) -> RowKey {
        match self {
            Self::Ssh((_, connection, _)) => RowKey::Ssh(connection.id),
            #[cfg(windows)]
            Self::Local(shell, _) => RowKey::Local(shell),
        }
    }

    fn icon(self, state: &Workspace) -> Element<'a, Message> {
        let colors = state.appearance.colors();
        let (icon, name, host, target, connected, select, open, menu) = match self {
            Self::Ssh((id, connection, connected)) => (
                Icon::Server,
                connection.name.as_str(),
                connection.host.as_str(),
                SessionTarget::Ssh(id),
                connected,
                Message::ClickConnection(id),
                Message::DoubleClickConnection(id),
                Some(TreeTarget::Connection(connection.id)),
            ),
            #[cfg(windows)]
            Self::Local(shell, connected) => (
                Icon::Terminal,
                shell.label(),
                "Windows",
                SessionTarget::Local(shell),
                connected,
                Message::SelectLocalSession(shell),
                Message::OpenLocalSession(shell),
                None,
            ),
        };
        let active = state
            .active
            .is_some_and(|id| state.sessions[&id].target == target);
        let color = if active {
            colors.accent
        } else if connected {
            colors.online
        } else {
            colors.tool
        };
        let icon = mouse_area(icon_contents(icon, color))
            .on_press(select.clone())
            .on_double_click(open);
        let button = button(icon)
            .padding(0)
            .style(if active { selected } else { quiet })
            .on_press(select);
        let mut hit_area = mouse_area(button);
        if let Some(target) = menu {
            hit_area = hit_area.on_right_press(Message::OpenTreeMenu(target));
        }
        let details = column![
            interface_text(name).color(colors.tooltip_ink),
            interface_text(host).size(12).color(colors.tooltip_ink),
        ]
        .spacing(2);
        let icon = tooltip(hit_area, details, tooltip::Position::Right)
            .padding(8)
            .gap(4)
            .delay(Duration::from_millis(250))
            .style(move |_| container::Style {
                border: border::rounded(4),
                ..surface(colors.tooltip)
            });
        keyed_row(self.key(), container(icon).center_x(Length::Fill).into())
    }

    fn row(self, state: &Workspace) -> Element<'a, Message> {
        let content = match self {
            Self::Ssh((id, connection, connected)) => {
                connection_row(id, connection, connected, state)
            }
            #[cfg(windows)]
            Self::Local(shell, connected) => super::local_shell_row(shell, connected, state),
        };
        keyed_row(self.key(), content)
    }
}

pub(super) fn rail<'a>(
    state: &'a Workspace,
    connections: &ConnectionTree<'a>,
    files_available: bool,
) -> Element<'a, Message> {
    let colors = state.appearance.colors();
    let toggle = |icon, expanded, action: Message, title: &'static str| {
        let button = control(
            icon,
            if expanded { colors.ink } else { colors.tool },
            32,
            32,
            action,
            title,
            if expanded { panel_open } else { panel_closed },
        );
        container(button).center_x(Length::Fill).padding([7, 0])
    };
    let sidebar = toggle(
        Icon::Network,
        state.sidebar_expanded,
        Message::ToggleSidebar,
        if state.sidebar_expanded {
            tr("Collapse connections")
        } else {
            tr("Expand connections")
        },
    );
    let mut rail = column![sidebar]
        .width(SIDEBAR_RAIL_WIDTH)
        .height(Length::Fill);
    if state.sidebar_expanded {
        rail = rail.push(space().height(Length::Fill));
    } else {
        let separator = || container(horizontal_rule(colors.rule)).padding([0, 8]);
        rail = rail
            .push(separator())
            .push(space().height(6))
            .push(tree(state, connections));
        if files_available {
            rail = rail.push(space().height(6)).push(separator());
        }
    }
    if files_available {
        rail = rail.push(toggle(
            Icon::FolderOpen,
            state.files_expanded,
            Message::Files(FileAction::TogglePanel),
            if state.files_expanded {
                tr("Collapse files")
            } else {
                tr("Expand files")
            },
        ));
    }
    rail.into()
}

fn tree<'a>(state: &'a Workspace, connections: &ConnectionTree<'a>) -> Element<'a, Message> {
    let mut rows = keyed_column![].spacing(2).width(Length::Fill);
    #[cfg(windows)]
    if connections.has_standalone_local_group() {
        let group = SidebarGroup::Local;
        let expanded = connections.filtering || state.local_group_expanded;
        rows = rows.push(
            RowKey::Group(group),
            group_icon(state, group, Message::ToggleLocalGroup, None, expanded),
        );
        if expanded {
            for &(shell, connected) in &connections.local_shells {
                let item = RailConnection::Local(shell, connected);
                rows = rows.push(item.key(), item.icon(state));
            }
        }
    }
    for &connection in &connections.root_connections {
        let item = RailConnection::Ssh(connection);
        rows = rows.push(item.key(), item.icon(state));
    }
    for (id, _, expanded) in connections.visible_groups(|id| state.groups[id].expanded) {
        let group = SidebarGroup::Saved(state.groups[id].id);
        rows = rows.push(
            RowKey::Group(group),
            group_icon(
                state,
                group,
                Message::SelectGroup(id),
                (!connections.filtering).then_some(Message::ToggleGroup(id)),
                expanded,
            ),
        );
        if expanded {
            #[cfg(windows)]
            if connections.local_group == Some(id) {
                for &(shell, connected) in &connections.local_shells {
                    let item = RailConnection::Local(shell, connected);
                    rows = rows.push(item.key(), item.icon(state));
                }
            }
            for &connection in &connections.members[id] {
                let item = RailConnection::Ssh(connection);
                rows = rows.push(item.key(), item.icon(state));
            }
        }
    }
    pane_scroll(rows).into()
}

fn group_icon(
    state: &Workspace,
    group: SidebarGroup,
    select: Message,
    toggle: Option<Message>,
    expanded: bool,
) -> Element<'static, Message> {
    let colors = state.appearance.colors();
    let hovered = state
        .sidebar_group_hover
        .is_some_and(|hover| hover.group == group);
    let (active, menu) = match group {
        SidebarGroup::Saved(id) => (
            state.selected_group == Some(id),
            Some(TreeTarget::Group(id)),
        ),
        #[cfg(windows)]
        SidebarGroup::Local => (false, None),
    };
    let color = if expanded || active || hovered {
        colors.accent
    } else {
        colors.tool
    };
    let mut icon = mouse_area(icon_contents(Icon::Folder, color)).on_press(select.clone());
    if let Some(toggle) = toggle {
        icon = icon.on_double_click(toggle);
    }
    let icon = button(icon)
        .padding(0)
        .style(if active || hovered { selected } else { quiet })
        .on_press(select);
    let mut icon = mouse_area(icon);
    if let Some(target) = menu {
        icon = icon.on_right_press(Message::OpenTreeMenu(target));
    }
    let mut row = stack![icon];
    if !hovered {
        row = row.push(Element::new(HoverArea::Anchor(group)));
    }
    keyed_row(
        RowKey::Group(group),
        container(row).center_x(Length::Fill).into(),
    )
}

fn icon_contents(icon: Icon, color: Color) -> Element<'static, Message> {
    container(
        icon.draw(color)
            .width(TREE_ICON_SIZE)
            .height(TREE_ICON_SIZE),
    )
    .center_x(ICON_BUTTON_WIDTH)
    .center_y(ICON_BUTTON_HEIGHT)
    .into()
}

pub(super) fn popup<'a>(
    state: &'a Workspace,
    connections: &ConnectionTree<'a>,
    hover: SidebarGroupHover,
) -> Option<Element<'a, Message>> {
    let colors = state.appearance.colors();
    let mut items = Vec::new();
    let name = match hover.group {
        SidebarGroup::Saved(group) => {
            let (root, _, _) = connections
                .visible_groups(|id| state.groups[id].expanded)
                .find(|&(id, _, _)| state.groups[id].id == group)?;
            let mut pending = vec![root];
            while let Some(id) = pending.pop() {
                #[cfg(windows)]
                if connections.local_group == Some(id) {
                    items.extend(
                        connections
                            .local_shells
                            .iter()
                            .map(|&(shell, connected)| RailConnection::Local(shell, connected)),
                    );
                }
                items.extend(
                    connections.members[id]
                        .iter()
                        .copied()
                        .map(RailConnection::Ssh),
                );
                pending.extend(connections.children[id].iter().rev().copied());
            }
            state.groups[root].name.as_str()
        }
        #[cfg(windows)]
        SidebarGroup::Local => {
            if !connections.has_standalone_local_group() {
                return None;
            }
            items.extend(
                connections
                    .local_shells
                    .iter()
                    .map(|&(shell, connected)| RailConnection::Local(shell, connected)),
            );
            tr("local")
        }
    };

    Some(
        responsive(move |size| {
            let height = (POPUP_HEADER_HEIGHT
                + POPUP_PADDING * 2.0
                + items.len().max(1) as f32 * CONNECTION_ROW_HEIGHT)
                .min(POPUP_MAX_HEIGHT)
                .min(size.height);
            let x = SIDEBAR_RAIL_WIDTH;
            let y = hover.anchor.y.clamp(0.0, (size.height - height).max(0.0));
            let width = POPUP_WIDTH.min((size.width - x).max(0.0));
            let bounds = Rectangle {
                x,
                y,
                width,
                height,
            };
            let heading = container(clipped_text(interface_text(name).color(colors.ink)))
                .padding([0, 8])
                .center_y(POPUP_HEADER_HEIGHT);
            let mut rows = keyed_column![].width(Length::Fill);
            for &item in &items {
                rows = rows.push(item.key(), item.row(state));
            }
            let content: Element<'_, Message> = if items.is_empty() {
                container(interface_text(tr("No connections")).color(colors.secondary))
                    .padding([0, 8])
                    .center_y(CONNECTION_ROW_HEIGHT)
                    .into()
            } else {
                pane_scroll(rows).into()
            };
            let panel = container(column![heading, content])
                .width(width)
                .height(height)
                .padding(POPUP_PADDING)
                .style(move |_| container::Style {
                    border: border::rounded(7).width(1).color(colors.rule),
                    shadow: Shadow {
                        color: Color::BLACK.scale_alpha(0.24),
                        offset: Vector::new(0.0, 4.0),
                        blur_radius: 12.0,
                    },
                    ..surface(colors.panel)
                });
            stack![
                Element::new(HoverArea::Popup { hover, bounds }),
                pin(opaque(panel)).x(x).y(y),
            ]
            .into()
        })
        .into(),
    )
}

fn keyed_row(key: RowKey, content: Element<'_, Message>) -> Element<'_, Message> {
    Element::new(KeyedRow { key, content })
}

struct KeyedRow<'a> {
    key: RowKey,
    content: Element<'a, Message>,
}

impl Widget<Message, Theme, Renderer> for KeyedRow<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<RowKey>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(self.key)
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        // Iced's keyed column can reuse a slot after a reorder. Keep click and hover state with the row's identity.
        let previous = tree.state.downcast_mut::<RowKey>();
        if *previous == self.key {
            tree.children[0].diff(self.content.as_widget());
        } else {
            *previous = self.key;
            tree.children[0] = Tree::new(&self.content);
        }
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'a>(
        &'a mut self,
        tree: &'a mut Tree,
        layout: Layout<'a>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'a, Message, Theme, Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

enum HoverArea {
    Anchor(SidebarGroup),
    Popup {
        hover: SidebarGroupHover,
        bounds: Rectangle,
    },
}

impl Widget<Message, Theme, Renderer> for HoverArea {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fill, Length::Fill, Size::ZERO))
    }

    fn update(
        &mut self,
        _tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        match self {
            Self::Anchor(group) => {
                if let Event::Mouse(mouse::Event::CursorMoved { position }) = event
                    && let Some(mut anchor) = layout.bounds().intersection(viewport)
                    && let Some(local) = cursor.position_over(anchor)
                {
                    // Scrollable translates its cursor and viewport. The mouse event keeps window coordinates.
                    let offset = *position - local;
                    anchor.x += offset.x;
                    anchor.y += offset.y;
                    shell.publish(Message::HoverSidebarGroup(SidebarGroupHover {
                        group: *group,
                        anchor,
                    }));
                }
            }
            Self::Popup { hover, bounds } => {
                let mut anchor = hover.anchor;
                // Keep the popup open across the gap from the trigger to the list.
                anchor.width = (bounds.x - anchor.x).max(anchor.width);
                let dismiss = match event {
                    Event::Mouse(mouse::Event::CursorMoved { position }) => {
                        !anchor.contains(*position) && !bounds.contains(*position)
                    }
                    Event::Mouse(mouse::Event::ButtonPressed(_)) => {
                        !cursor.land().is_over(anchor) && !cursor.land().is_over(*bounds)
                    }
                    Event::Mouse(mouse::Event::WheelScrolled { .. }) => {
                        !cursor.land().is_over(*bounds)
                    }
                    Event::Mouse(mouse::Event::CursorLeft)
                    | Event::Window(window::Event::Unfocused | window::Event::Resized(_)) => true,
                    _ => false,
                };
                if dismiss {
                    shell.publish(Message::DismissSidebarGroup(hover.group));
                }
            }
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        _renderer: &mut Renderer,
        _theme: &Theme,
        _style: &iced::advanced::renderer::Style,
        _layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
    }
}
