mod chrome;
mod command_history;
mod connection_rail;
mod editor;
mod files;
mod remote_editor;
mod resize;
mod terminal_completion;
mod terminal_continuation;
mod terminal_scrollbar;
mod terminal_selection;
mod tree_menu;

use std::{fmt::Write, time::Duration};

use iced::widget::{
    Column, button, column, container, keyed_column, mouse_area, opaque, row, scrollable, sensor,
    space, stack, text, text_input, tooltip,
};
use iced::{Alignment, Color, Element, Length, Padding, Theme, border, mouse};

use crate::icons::Icon;
use crate::model::{
    CommandHistoryAction, CommandHistoryDialog, ConnectionFilter, Management, SearchChange,
    SearchNavigation, Session, SessionStatus, SessionTarget, TerminalCompletion,
    TerminalContinuationAction, TerminalSearch, TreeTarget, Workspace,
};
use crate::storage::Connection;
use crate::style::*;
use crate::terminal::{CELL_HEIGHT, CELL_WIDTH, HistorySource, RowNumber, Screen, ScreenRow, Size};
use crate::{
    COMMAND_HISTORY_CONNECTION_TREE, CONNECTION_TREE, Message, TAB_STRIP, TERMINAL_SEARCH,
    TERMINAL_SEARCH_POSITION,
};
use resize::{ResizeEdge, ResizeTarget};
pub(crate) use terminal_completion::reveal_terminal_completion;
use terminal_scrollbar::TerminalScrollbar;
use terminal_selection::TerminalSurface;

const TREE_ICON_SIZE: u32 = 16;
const SIDEBAR_RAIL_WIDTH: f32 = 40.0;
pub(crate) const TAB_WIDTH: f32 = 180.0;

pub(crate) fn workspace(state: &Workspace) -> Element<'_, Message> {
    let colors = state.appearance.colors();
    let connections = ConnectionTree::new(state, ConnectionTreeView::Sidebar);
    let session = state.active.map(|id| (id, &state.sessions[&id]));
    let mut workspace = column![tab_bar(state)]
        .width(Length::Fill)
        .height(Length::Fill);
    if let Some(error) = state
        .storage_error
        .as_ref()
        .or(state.command_history_cleanup_error.as_ref())
        .or(state.appearance_error.as_ref())
    {
        workspace = workspace.push(container(text(error).size(13).color(colors.error)).padding(12));
    }
    if let Some((id, session)) = session {
        workspace = workspace.push(terminal(
            id,
            session,
            state.terminal_focused,
            state.keyboard_modifiers.shift(),
            state.appearance,
            state
                .terminal_completion
                .as_ref()
                .filter(|completion| completion.session == id && !completion.dismissed),
        ));
    }
    let divider = if state.sidebar_expanded {
        Element::new(ResizeEdge {
            target: ResizeTarget::Sidebar(state.sidebar_width()),
            colors,
        })
    } else {
        vertical_rule(colors.rule, Length::Fill)
    };
    let body = row![sidebar(state, &connections), divider, workspace].height(Length::Fill);
    let mut body = column![
        container(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true)
    ]
    .height(Length::Fill);
    if session.is_none_or(|(_, session)| session.ssh_profile().is_some()) {
        body = body.push(files::panel(state));
    }
    let body = sensor(body).on_resize(|size| Message::WorkspaceResized {
        width: size.width,
        file_panel_height_limit: files::height_limit(size.height),
    });
    let frame = chrome::frame(
        body.into(),
        session.map(|(_, session)| {
            let (protocol, address) = match session.target {
                SessionTarget::Ssh(profile) => {
                    ("SSH", state.profiles[profile].connection.address())
                }
                #[cfg(windows)]
                SessionTarget::Local(shell) => ("Local", shell.name().to_owned()),
            };
            (protocol, address, session.is_connected())
        }),
        state.window_state,
        state.appearance,
        state.can_manage_tree() && state.tree_menu.is_none(),
        state.can_manage_command_history(),
    );
    let mut layers = stack![frame];
    if !state.sidebar_expanded
        && let Some(hover) = state.sidebar_group_hover
    {
        let popup = connection_rail::popup(state, &connections, hover).unwrap_or_else(|| {
            sensor(space().width(Length::Fill).height(Length::Fill))
                .key(hover.group)
                .on_show(move |_| Message::DismissSidebarGroup(hover.group))
                .into()
        });
        layers = layers.push(popup);
    }
    if let Some(draft) = &state.group_draft {
        layers = layers.push(editor::group_dialog(
            draft,
            state,
            state.can_save_group(draft),
            colors,
        ));
    } else if let Some(draft) = &state.editor {
        layers = layers.push(editor::connection_editor(
            draft,
            state,
            state.testing(),
            colors,
        ));
    }
    if let Some(menu) = state.tree_menu {
        layers = layers.push(tree_menu::menu(menu, colors));
    }
    if let Some(menu) = state.tab_menu {
        layers = layers.push(tree_menu::tab_menu(menu, &state.tabs, colors));
    }
    if let Some(menu) = state.terminal_menu {
        layers = layers.push(tree_menu::terminal_menu(menu, colors));
    }
    if let Some(menu) = &state.file_menu {
        layers = layers.push(files::context_menu(
            menu,
            session.map(|(_, session)| session),
            colors,
        ));
    }
    if let Some(management) = &state.management {
        layers = layers.push(match management {
            Management::Move(draft) => editor::move_dialog(draft, state, colors),
            Management::Delete(draft) => editor::delete_dialog(draft, colors),
        });
    }
    if let Some(draft) = &state.directory_draft {
        layers = layers.push(editor::directory_dialog(
            draft,
            state.can_create_directory(draft),
            colors,
        ));
    }
    if let Some(file) = &state.remote_editor {
        let connected = state.remote_editor_connected();
        layers = layers.push(remote_editor::dialog(file, connected, colors));
        if let Some(confirmation) = file.confirmation {
            layers = layers.push(remote_editor::confirmation(confirmation, connected, colors));
        }
    }
    if let Some(task) = &state.file_task
        && !task.choosing_destination()
    {
        layers = layers.push(editor::file_task_dialog(
            task,
            state.can_run_file_task(task),
            colors,
        ));
    }
    if let Some(draft) = &state.terminal_send_dialog {
        layers = layers.push(editor::terminal_send_dialog(
            draft,
            session.is_some_and(|(_, session)| session.supports_bracketed_paste()),
            colors,
        ));
    }
    if let Some(dialog) = &state.command_history_dialog {
        layers = layers.push(command_history::dialog(state, dialog, colors));
    }
    #[cfg(windows)]
    if let Some(update) = &state.update_dialog {
        layers = layers.push(editor::update_dialog(update, colors));
    }
    if let Some(prompt) = state.trust.front() {
        layers = layers.push(editor::host_verification(prompt, colors));
    }
    layers.push(tree_menu::click_position()).into()
}

fn sidebar<'a>(state: &'a Workspace, connections: &ConnectionTree<'a>) -> Element<'a, Message> {
    let colors = state.appearance.colors();
    let (width, content): (f32, Element<'_, Message>) = if state.sidebar_expanded {
        (
            state.sidebar_width(),
            connection_sidebar(state, connections).into(),
        )
    } else {
        let expand = container(sidebar_toggle(false, colors))
            .center_x(Length::Fill)
            .padding([8, 0]);
        (
            SIDEBAR_RAIL_WIDTH,
            column![expand, connection_rail::tree(state, connections)].into(),
        )
    };
    container(content)
        .width(width)
        .height(Length::Fill)
        .style(move |_| surface(colors.sidebar))
        .into()
}

fn sidebar_toggle(expanded: bool, colors: &'static Colors) -> Element<'static, Message> {
    let (icon, title) = if expanded {
        (Icon::CollapseSidebar, "Collapse connections")
    } else {
        (Icon::ExpandSidebar, "Expand connections")
    };
    control(
        icon,
        colors.tool,
        28,
        32,
        Message::ToggleSidebar,
        title,
        quiet,
    )
}

fn connection_sidebar<'a>(
    state: &'a Workspace,
    connections: &ConnectionTree<'a>,
) -> Column<'a, Message> {
    let colors = state.appearance.colors();
    let search = text_input("Search name or IP", &state.connection_query)
        .font(UI_FONT)
        .size(TERMINAL_FONT_SIZE)
        .padding([7, 8])
        .width(Length::Fill)
        .style(connection_input)
        .on_input(Message::SearchConnections);
    let filter = control(
        Icon::Filter,
        colors.accent,
        32,
        32,
        Message::ToggleConnectionFilter,
        "Filter connections",
        if state.filter_menu_open || state.connection_filter != ConnectionFilter::All {
            selected
        } else {
            accent
        },
    );
    let mut controls = column![
        row![search, filter, sidebar_toggle(true, colors)]
            .spacing(8)
            .align_y(Alignment::Center)
    ]
    .spacing(6);
    if state.filter_menu_open {
        let option = |label: &'static str, filter| {
            button(interface_text(label))
                .padding([5, 8])
                .style(if state.connection_filter == filter {
                    selected
                } else {
                    quiet
                })
                .on_press(Message::SetConnectionFilter(filter))
        };
        controls = controls.push(
            row![
                option("All", ConnectionFilter::All),
                option("Connected", ConnectionFilter::Connected),
                option("Disconnected", ConnectionFilter::Disconnected),
            ]
            .spacing(4)
            .wrap(),
        );
    }
    column![
        container(controls).padding([8, 12]),
        connection_tree(state, connections, ConnectionTreeView::Sidebar)
    ]
}

type ConnectionItem<'a> = (usize, &'a Connection, bool);

#[derive(Clone, Copy)]
enum ConnectionTreeView<'a> {
    Sidebar,
    History(&'a CommandHistoryDialog),
}

struct ConnectionTree<'a> {
    filtering: bool,
    roots: Vec<usize>,
    children: Vec<Vec<usize>>,
    counts: Vec<usize>,
    root_connections: Vec<ConnectionItem<'a>>,
    members: Vec<Vec<ConnectionItem<'a>>>,
    #[cfg(windows)]
    local_group: Option<usize>,
    #[cfg(windows)]
    local_shells: Vec<(crate::local::Shell, bool)>,
}

impl<'a> ConnectionTree<'a> {
    fn new(state: &'a Workspace, view: ConnectionTreeView<'_>) -> Self {
        let (query, filter) = match view {
            ConnectionTreeView::Sidebar => (
                state.connection_query.trim().to_lowercase(),
                state.connection_filter,
            ),
            ConnectionTreeView::History(dialog) => (
                dialog.connection_query.trim().to_lowercase(),
                ConnectionFilter::All,
            ),
        };
        let filtering = !query.is_empty() || filter != ConnectionFilter::All;
        let mut members = vec![Vec::new(); state.groups.len()];
        let mut root_connections = Vec::new();
        let mut connected_profiles = vec![false; state.profiles.len()];
        for session in state.sessions.values() {
            if let Some(profile) = session.ssh_profile() {
                connected_profiles[profile] |= session.is_connected();
            }
        }
        for (id, profile) in state.profiles.iter().enumerate() {
            let connection = &profile.connection;
            let connected = connected_profiles[id];
            if filter.matches(connected)
                && (query.is_empty()
                    || connection.name.to_lowercase().contains(query.as_str())
                    || connection.host.to_lowercase().contains(query.as_str())
                    || matches!(view, ConnectionTreeView::History(_))
                        && connection.address().to_lowercase().contains(query.as_str()))
            {
                if let Some(group) = profile.group {
                    members[group].push((id, connection, connected));
                } else {
                    root_connections.push((id, connection, connected));
                }
            }
        }

        let mut counts: Vec<_> = members.iter().map(Vec::len).collect();
        let hierarchy = state.group_tree();
        #[cfg(windows)]
        let local_group = crate::model::Group::local_index(&state.groups);
        #[cfg(windows)]
        let local_shells: Vec<_> = crate::local::Shell::ALL
            .into_iter()
            .filter_map(|shell| {
                let connected = state.sessions.values().any(|session| {
                    session.target == SessionTarget::Local(shell) && session.is_connected()
                });
                (filter.matches(connected)
                    && (shell.name().contains(query.as_str()) || "local".contains(query.as_str())))
                .then_some((shell, connected))
            })
            .collect();
        #[cfg(windows)]
        if let Some(id) = local_group {
            counts[id] += local_shells.len();
        }
        // Visit children before parents to include all descendants in each count.
        for id in hierarchy.parent_order().into_iter().rev() {
            if let Some(parent) = state.groups[id].parent {
                let count = counts[id];
                counts[parent] += count;
            }
        }

        Self {
            filtering,
            roots: hierarchy.roots,
            children: hierarchy.children,
            counts,
            root_connections,
            members,
            #[cfg(windows)]
            local_group,
            #[cfg(windows)]
            local_shells,
        }
    }

    fn visible_groups<'b>(
        &'b self,
        is_expanded: impl Fn(usize) -> bool + 'b,
    ) -> impl Iterator<Item = (usize, u32, bool)> + 'b {
        let mut pending: Vec<_> = self.roots.iter().rev().map(|&id| (id, 0u32)).collect();
        std::iter::from_fn(move || {
            while let Some((id, depth)) = pending.pop() {
                if self.filtering && self.counts[id] == 0 {
                    continue;
                }
                let expanded = self.filtering || is_expanded(id);
                if expanded {
                    pending.extend(
                        self.children[id]
                            .iter()
                            .rev()
                            .map(|&child| (child, depth + 1)),
                    );
                }
                return Some((id, depth, expanded));
            }
            None
        })
    }

    #[cfg(windows)]
    fn has_standalone_local_group(&self) -> bool {
        self.local_group.is_none() && !self.local_shells.is_empty()
    }
}

fn connection_tree<'a>(
    state: &'a Workspace,
    connections: &ConnectionTree<'a>,
    view: ConnectionTreeView<'a>,
) -> Element<'a, Message> {
    let colors = state.appearance.colors();
    let filtering = connections.filtering;
    let is_expanded = |id: usize| match view {
        ConnectionTreeView::Sidebar => state.groups[id].expanded,
        ConnectionTreeView::History(dialog) => dialog.expanded_groups.contains(&id),
    };
    let leaf = |id, connection: &'a Connection, connected| -> Element<'a, Message> {
        match view {
            ConnectionTreeView::Sidebar => connection_row(id, connection, connected, state),
            ConnectionTreeView::History(dialog) => history_connection_row(
                &connection.name,
                interface_text(connection.address()).size(12),
                Icon::Server,
                HistorySource::Ssh(connection.id),
                dialog,
                colors,
            ),
        }
    };

    let mut tree = Column::new().width(Length::Fill);
    let mut has_entries = false;
    #[cfg(windows)]
    if connections.has_standalone_local_group() {
        let (expanded, toggle) = match view {
            ConnectionTreeView::Sidebar => (
                filtering || state.local_group_expanded,
                Some(Message::ToggleLocalGroup),
            ),
            ConnectionTreeView::History(dialog) => (
                filtering || dialog.local_group_expanded,
                (!filtering).then_some(Message::CommandHistory(
                    CommandHistoryAction::ToggleLocalGroup,
                )),
            ),
        };
        tree = tree.push(
            button(group_heading(
                "local",
                connections.local_shells.len(),
                0,
                expanded,
                colors,
            ))
            .width(Length::Fill)
            .padding(0)
            .style(quiet)
            .on_press_maybe(toggle),
        );
        if expanded {
            tree = tree.push(local_shell_rows(state, &connections.local_shells, view));
        }
        has_entries = true;
    }
    if !connections.root_connections.is_empty() {
        let mut root_rows = keyed_column![].spacing(1);
        for &(id, connection, connected) in &connections.root_connections {
            root_rows = root_rows.push(connection.id, leaf(id, connection, connected));
        }
        tree = tree.push(root_rows);
        has_entries = true;
    }
    for (group_id, depth, expanded) in connections.visible_groups(is_expanded) {
        if depth == 0 && has_entries {
            tree = tree.push(
                container(horizontal_rule(colors.rule))
                    .padding(Padding::default().top(6).bottom(6).left(8).right(8)),
            );
        }
        has_entries = true;
        let group = &state.groups[group_id];
        let indent = depth.min(7) * 20;
        let heading = group_heading(
            &group.name,
            connections.counts[group_id],
            indent,
            expanded,
            colors,
        );
        let heading: Element<'a, Message> = match view {
            ConnectionTreeView::Sidebar => {
                let select = Message::SelectGroup(group_id);
                let heading = mouse_area(heading).on_press(select.clone());
                let heading = if filtering {
                    heading
                } else {
                    heading.on_double_click(Message::ToggleGroup(group_id))
                };
                mouse_area(
                    button(heading)
                        .width(Length::Fill)
                        .padding(0)
                        .on_press(select)
                        .style(if state.selected_group == Some(group.id) {
                            selected
                        } else {
                            quiet
                        }),
                )
                .on_right_press(Message::OpenTreeMenu(TreeTarget::Group(group.id)))
                .into()
            }
            ConnectionTreeView::History(_) => button(heading)
                .width(Length::Fill)
                .padding(0)
                .style(quiet)
                .on_press_maybe((!filtering).then_some(Message::CommandHistory(
                    CommandHistoryAction::ToggleGroup(group_id),
                )))
                .into(),
        };
        tree = tree.push(heading);
        if expanded {
            #[cfg(windows)]
            if Some(group_id) == connections.local_group && !connections.local_shells.is_empty() {
                tree = tree.push(local_shell_rows(state, &connections.local_shells, view));
            }
            let mut rows = keyed_column![].spacing(1);
            for &(id, connection, connected) in &connections.members[group_id] {
                rows = rows.push(connection.id, leaf(id, connection, connected));
            }
            if !connections.members[group_id].is_empty() {
                tree =
                    tree.push(container(rows).padding(Padding::default().top(3).left(32 + indent)));
            }
        }
    }
    if filtering && !has_entries {
        tree = tree.push(
            container(interface_text("No matching connections").color(colors.secondary))
                .padding([10, 8]),
        );
    }
    let tree = pane_scroll(container(tree).padding(Padding::default().left(8).right(8).bottom(8)));
    match view {
        ConnectionTreeView::Sidebar => tree
            .id(CONNECTION_TREE)
            .on_scroll(|viewport| Message::ScrollConnectionTree(viewport.absolute_offset().y))
            .into(),
        ConnectionTreeView::History(_) => tree.id(COMMAND_HISTORY_CONNECTION_TREE).into(),
    }
}

fn group_heading<'a>(
    name: &'a str,
    count: usize,
    indent: u32,
    expanded: bool,
    colors: &'static Colors,
) -> iced::widget::Row<'a, Message> {
    let arrow = if expanded { Icon::Down } else { Icon::Right };
    row![
        arrow.draw(colors.tool),
        space().width(9),
        Icon::Folder
            .draw(colors.tool)
            .width(TREE_ICON_SIZE)
            .height(TREE_ICON_SIZE),
        space().width(9),
        clipped_text(interface_text(name).color(colors.ink)),
        interface_text(count.to_string())
            .color(colors.secondary)
            .width(24)
            .align_x(Alignment::Center),
    ]
    .padding(Padding::default().left(8 + indent).right(12))
    .width(Length::Fill)
    .height(24)
    .align_y(Alignment::Center)
}

#[cfg(windows)]
fn local_shell_rows(
    state: &Workspace,
    shells: &[(crate::local::Shell, bool)],
    view: ConnectionTreeView<'_>,
) -> Element<'static, Message> {
    let mut rows = keyed_column![].spacing(1);
    for &(shell, connected) in shells {
        let row = match view {
            ConnectionTreeView::Sidebar => local_shell_row(shell, connected, state),
            ConnectionTreeView::History(dialog) => history_connection_row(
                shell.name(),
                interface_text("Windows").size(12),
                Icon::Terminal,
                HistorySource::Local(shell),
                dialog,
                state.appearance.colors(),
            ),
        };
        rows = rows.push(shell.name(), row);
    }
    container(rows)
        .padding(Padding::default().top(3).left(32))
        .into()
}

fn history_connection_row<'a>(
    name: &'a str,
    subtitle: text::Text<'a>,
    icon: Icon,
    source: HistorySource,
    dialog: &CommandHistoryDialog,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let active = dialog.selected == Some(source);
    button(connection_contents(
        name, subtitle, icon, None, active, colors,
    ))
    .width(Length::Fill)
    .padding(0)
    .style(if active { selected } else { quiet })
    .on_press(Message::CommandHistory(CommandHistoryAction::Select(
        source,
    )))
    .into()
}

#[cfg(windows)]
fn local_shell_row(
    shell: crate::local::Shell,
    connected: bool,
    state: &Workspace,
) -> Element<'static, Message> {
    let colors = state.appearance.colors();
    let active = state
        .active
        .is_some_and(|id| state.sessions[&id].target == SessionTarget::Local(shell));
    let contents = connection_contents(
        shell.name(),
        interface_text("Windows"),
        Icon::Terminal,
        Some(connected),
        active,
        colors,
    );
    let select = Message::SelectLocalSession(shell);
    button(
        mouse_area(contents)
            .on_press(select.clone())
            .on_double_click(Message::OpenLocalSession(shell)),
    )
    .width(Length::Fill)
    .padding(0)
    .style(if active { selected } else { quiet })
    .on_press(select)
    .into()
}

fn clipped_text(value: text::Text<'_>) -> Element<'_, Message> {
    container(value.wrapping(text::Wrapping::None))
        .width(Length::Fill)
        .clip(true)
        .into()
}

fn connection_row<'a>(
    id: usize,
    connection: &'a Connection,
    connected: bool,
    state: &Workspace,
) -> Element<'a, Message> {
    let colors = state.appearance.colors();
    let active = state.active_profile() == Some(id);
    let contents = connection_contents(
        &connection.name,
        interface_text(&connection.host).size(12),
        Icon::Server,
        Some(connected),
        active,
        colors,
    );
    let select = button(
        mouse_area(contents)
            .on_press(Message::ClickConnection(id))
            .on_double_click(Message::DoubleClickConnection(id)),
    )
    .width(Length::Fill)
    .padding(0)
    .style(if active { selected } else { quiet })
    .on_press(Message::ClickConnection(id));

    mouse_area(select)
        .on_right_press(Message::OpenTreeMenu(TreeTarget::Connection(connection.id)))
        .into()
}

fn connection_contents<'a>(
    name: &'a str,
    subtitle: text::Text<'a>,
    icon: Icon,
    connection_status: Option<bool>,
    active: bool,
    colors: &'static Colors,
) -> iced::widget::Row<'a, Message> {
    let marker = container(space().width(3).height(22)).style(move |_| container::Style {
        border: border::rounded(2),
        ..surface(if active {
            colors.focus
        } else {
            Color::TRANSPARENT
        })
    });
    let labels = column![
        clipped_text(interface_text(name).color(if active { colors.accent } else { colors.ink })),
        clipped_text(subtitle.color(colors.secondary)),
    ]
    .spacing(1)
    .width(Length::Fill);
    let icon = icon
        .draw(if active { colors.accent } else { colors.tool })
        .width(TREE_ICON_SIZE)
        .height(TREE_ICON_SIZE);
    let mut content = row![marker, space().width(12), icon, space().width(8), labels];
    if let Some(connected) = connection_status {
        content = content.push(dot(connected, colors));
    }
    content
        .push(space().width(10))
        .align_y(Alignment::Center)
        .height(36)
}

fn tab_bar(state: &Workspace) -> Element<'_, Message> {
    let colors = state.appearance.colors();
    let mut tabs = row![].align_y(Alignment::Center);
    for &id in &state.tabs {
        let active = state.active == Some(id);
        let name = match state.sessions[&id].target {
            SessionTarget::Ssh(profile) => state.profiles[profile].connection.name.as_str(),
            #[cfg(windows)]
            SessionTarget::Local(shell) => shell.name(),
        };
        let select =
            button(container(clipped_text(interface_text(name).color(colors.ink))).center_y(32))
                .width(Length::Fill)
                .height(32)
                .padding(Padding::default().left(10))
                .style(quiet)
                .on_press(Message::SelectSession(id));
        let close = control(
            Icon::Close,
            colors.tool,
            20,
            20,
            Message::CloseTab(id),
            "Close tab",
            quiet,
        );
        let background = if active {
            colors.terminal
        } else {
            colors.tab_bar
        };
        let stripe = container(space().height(2))
            .width(Length::Fill)
            .style(move |_| surface(if active { colors.focus } else { colors.tab_bar }));
        let tab = container(column![
            stripe,
            row![select, close]
                .align_y(Alignment::Center)
                .width(Length::Fill),
            horizontal_rule(if active { background } else { colors.rule }),
        ])
        .width(TAB_WIDTH - 1.0)
        .style(move |_| surface(background));
        tabs = tabs
            .push(mouse_area(tab).on_right_press(Message::OpenTabMenu(id)))
            .push(vertical_rule(colors.rule, 35));
    }
    let add = control(
        Icon::Plus,
        colors.tool,
        32,
        34,
        Message::OpenEditor(None),
        "New connection tab",
        quiet,
    );
    if state.storage_error.is_none() {
        tabs = tabs.push(add);
    }
    let rail = column![space().height(34), horizontal_rule(colors.rule)].width(Length::Fill);
    let tabs = scrollable(tabs)
        .direction(scrollable::Direction::Horizontal(
            scrollable::Scrollbar::new().width(3).scroller_width(3),
        ))
        .id(TAB_STRIP)
        .width(Length::Fill)
        .height(35);
    container(stack![rail, tabs])
        .style(move |_| surface(colors.tab_bar))
        .into()
}

fn terminal<'a>(
    id: usize,
    session: &'a Session,
    focused: bool,
    shift: bool,
    appearance: Appearance,
    completion: Option<&'a TerminalCompletion>,
) -> Element<'a, Message> {
    let colors = appearance.colors();
    let mut layout = Column::new().width(Length::Fill).height(Length::Fill);
    match &session.status {
        SessionStatus::Connecting => {
            let status = if session.ssh_profile().is_some() {
                "Connecting via SSH…"
            } else {
                "Starting local terminal…"
            };
            layout =
                layout.push(container(text(status).size(13).color(colors.secondary)).padding(8));
        }
        SessionStatus::Offline(reason) | SessionStatus::Failed(reason) => {
            let color = if matches!(&session.status, SessionStatus::Failed(_)) {
                colors.error
            } else {
                colors.ink
            };
            let action = |label, message| {
                button(interface_text(label))
                    .padding([4, 8])
                    .style(accent)
                    .on_press(message)
            };
            let label = if session.ssh_profile().is_some() {
                "Reconnect"
            } else {
                "Restart"
            };
            let mut actions = row![
                text(reason).size(13).color(color).width(Length::Fill),
                action(label, Message::RetrySession(id)),
            ];
            if let Some(profile) = session.ssh_profile() {
                actions = actions.push(action(
                    "Edit connection",
                    Message::OpenEditor(Some(profile)),
                ));
            }
            layout = layout.push(
                container(actions.spacing(8).align_y(Alignment::Center))
                    .padding(8)
                    .width(Length::Fill)
                    .style(move |_| surface(colors.title_bar)),
            );
        }
        SessionStatus::Connected => {}
    }
    let notice: Option<Element<'_, Message>> = if session
        .continuation
        .as_ref()
        .is_some_and(|draft| draft.setting_up_paste())
    {
        Some(
            container(
                text("Enabling bracketed paste…")
                    .size(12)
                    .color(colors.secondary),
            )
            .padding(8)
            .into(),
        )
    } else if let Some((error, tab)) = session.multiline_enable_prompt() {
        let action = |label, permanent| {
            button(interface_text(label).size(12))
                .padding([2, 6])
                .style(move |_, status| button::Style {
                    text_color: if status == button::Status::Active {
                        colors.ink
                    } else {
                        colors.accent
                    },
                    ..Default::default()
                })
                .on_press(Message::TerminalContinuation {
                    session: id,
                    tab,
                    action: TerminalContinuationAction::EnableMultiline { permanent },
                })
        };
        Some(
            container(
                row![
                    text(error).size(12).color(colors.error).width(Length::Fill),
                    action("Enable temporarily", false),
                    action("Enable permanently", true),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding(8)
            .into(),
        )
    } else {
        session.input_error.map(|error| {
            container(text(error).size(12).color(colors.error))
                .padding(8)
                .into()
        })
    };
    let queued = session.remaining_paste_lines();
    let has_feedback = notice.is_some() || queued > 0;
    let mut feedback = column(notice).width(Length::Fill);
    if queued > 0 {
        let cancel = button(interface_text("Cancel remaining"))
            .padding([4, 8])
            .style(quiet)
            .on_press(Message::CancelTerminalPaste(id));
        feedback = feedback.push(
            container(
                row![
                    text(format!("Waiting for the shell prompt · {queued} queued"))
                        .size(12)
                        .color(colors.secondary)
                        .width(Length::Fill),
                    cancel,
                ]
                .align_y(Alignment::Center)
                .spacing(8),
            )
            .padding([2, 8]),
        );
    }

    let search = session.search.as_ref();
    let screen = session.screen.as_ref().map_or_else(
        || Screen::empty(appearance),
        |screen| {
            let matches = search.and_then(|search| {
                search
                    .result
                    .as_ref()
                    .map(|result| (result, search.current))
            });
            screen.screen(
                appearance,
                matches,
                session.continuation.as_ref().map(|draft| &draft.origin),
                completion.and_then(|menu| menu.suggestions.first()),
            )
        },
    );
    if screen.searchable
        && let Some(search) = search
    {
        layout = layout.push(terminal_search_bar(
            id,
            search,
            session.search_case_sensitive,
            colors,
        ));
    }
    let feedback_at_bottom = screen
        .continuation_position
        .or(screen.cursor)
        .is_some_and(|(row, _)| row < 2);
    let gutter = terminal_gutter(id, &screen.rows, colors);
    let background = screen.background;
    let content = Element::new(TerminalSurface {
        session: id,
        tab: session.terminal_id(),
        revision: screen.selection_revision,
        rows: screen.rows,
        columns: screen.columns,
        shift,
        terminal: session
            .screen
            .as_ref()
            .filter(|_| session.is_connected())
            .cloned(),
        content: screen.content,
        foreground: screen.foreground,
        cursor: screen
            .cursor
            .filter(|_| focused && session.is_connected() && session.continuation.is_none())
            .map(|(line, column)| (line, column, screen.cursor_color)),
    });
    let content = if let (Some(draft), Some(tab), Some(position)) = (
        &session.continuation,
        session.terminal_id(),
        screen.continuation_position,
    ) {
        Element::new(terminal_continuation::TerminalContinuation {
            grid: content,
            editor: terminal_continuation::editor(
                id,
                tab,
                &draft.content,
                screen.foreground,
                background,
                colors.selected,
            ),
            position,
            command_rows: draft.origin.command_rows,
            background,
        })
    } else {
        content
    };
    let mut grid_layers = stack![content];
    if let (Some(menu), Some(position)) = (completion, screen.completion_position) {
        grid_layers = grid_layers.push(terminal_completion::anchor(menu, position, colors));
    }
    let grid = container(grid_layers)
        .width(Length::Fill)
        .height(Length::Fill)
        .clip(true)
        .style(move |_| surface(background));
    let resized = move |size| Message::ResizeTerminal(id, Size::from_pixels(size));
    let grid = sensor(grid).key(id).on_show(resized).on_resize(resized);
    let scrollbar = Element::new(TerminalScrollbar {
        session: id,
        tab: session.terminal_id(),
        position: screen.scroll_position,
        colors,
    });
    let terminal = mouse_area(
        container(
            row![row![gutter, grid].spacing(6).width(Length::Fill), scrollbar].height(Length::Fill),
        )
        .padding(Padding::from(8u16).right(2.0))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| surface(colors.terminal)),
    )
    .on_press(Message::FocusTerminal)
    .on_scroll(move |delta| {
        let lines = match delta {
            mouse::ScrollDelta::Lines { y, .. } => y * 3.0,
            mouse::ScrollDelta::Pixels { y, .. } => y / CELL_HEIGHT,
        };
        Message::ScrollTerminal(id, lines.round() as i32)
    });
    // Input feedback is drawn over the terminal so showing or clearing it
    // cannot resize the PTY while a draft is still anchored to the shell.
    let mut layers = stack![terminal];
    if has_feedback {
        let feedback = opaque(container(feedback).style(move |_| surface(background)));
        layers = layers.push(
            container(feedback)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_y(if feedback_at_bottom {
                    Alignment::End
                } else {
                    Alignment::Start
                }),
        );
    }
    layout.push(layers).into()
}

fn terminal_search_bar<'a>(
    id: usize,
    search: &'a TerminalSearch,
    case_sensitive: bool,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let matches = search.match_count();
    let query = text_input("Find in terminal", &search.query)
        .id(TERMINAL_SEARCH)
        .font(UI_FONT)
        .size(TERMINAL_FONT_SIZE)
        .padding([5, 8])
        .style(connection_input)
        .on_input(move |query| Message::ChangeTerminalSearch(id, SearchChange::Query(query)))
        .on_submit(Message::SubmitTerminalSearch(id));
    let match_case = tooltip(
        button(interface_text("Aa"))
            .padding([5, 7])
            .style(if case_sensitive { selected } else { quiet })
            .on_press(Message::ChangeTerminalSearch(
                id,
                SearchChange::ToggleCaseSensitivity,
            )),
        interface_text("Match case"),
        tooltip::Position::Bottom,
    );
    let icon_button = |icon: Icon, label, action| {
        tooltip(
            button(icon.draw(colors.tool))
                .padding(5)
                .style(quiet)
                .on_press_maybe(action),
            interface_text(label),
            tooltip::Position::Bottom,
        )
    };
    let navigation = |icon, label, target| {
        icon_button(
            icon,
            label,
            (matches > 0).then_some(Message::NavigateTerminalSearch(id, target)),
        )
    };
    container(
        row![
            query,
            match_case,
            terminal_search_count(id, search, matches, colors),
            navigation(Icon::FirstMatch, "First match", SearchNavigation::First,),
            navigation(
                Icon::Up,
                "Previous match (Shift+Enter)",
                SearchNavigation::Previous,
            ),
            navigation(Icon::Down, "Next match (Enter)", SearchNavigation::Next,),
            navigation(Icon::LastMatch, "Last match", SearchNavigation::Last,),
            icon_button(
                Icon::Close,
                "Close (Esc)",
                Some(Message::CloseTerminalSearch(id))
            ),
        ]
        .align_y(Alignment::Center)
        .spacing(6),
    )
    .padding([5, 8])
    .width(Length::Fill)
    .style(move |_| surface(colors.title_bar))
    .into()
}

fn terminal_search_count<'a>(
    id: usize,
    search: &'a TerminalSearch,
    matches: usize,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let total = if search.searching() {
        "…".into()
    } else {
        matches.to_string()
    };
    let current: Element<'a, Message> = if let Some(value) = &search.position_input {
        let invalid = !value.trim().is_empty()
            && !search.searching()
            && search
                .entered_position()
                .is_none_or(|index| index >= matches);
        let max_digits = usize::MAX.ilog10() as usize + 1;
        let digits = total.len().max(value.len().min(max_digits));
        text_input("", value)
            .id(TERMINAL_SEARCH_POSITION)
            .font(UI_FONT)
            .size(TERMINAL_FONT_SIZE)
            .padding([3, 5])
            .width((digits as f32 * CELL_WIDTH + 14.0).max(38.0))
            .style(move |theme, status| {
                let mut style = connection_input(theme, status);
                if invalid {
                    style.border.color = colors.validation;
                }
                style
            })
            .on_input(move |value| Message::ChangeTerminalSearchPosition(id, value))
            .on_submit(Message::NavigateTerminalSearch(
                id,
                SearchNavigation::GoToNumber,
            ))
            .into()
    } else if matches > 0 {
        let current = search
            .current
            .map_or_else(|| "–".into(), |index| (index + 1).to_string());
        tooltip(
            mouse_area(interface_text(current).color(colors.secondary))
                .interaction(mouse::Interaction::Text)
                .on_double_click(Message::EditTerminalSearchPosition(id)),
            interface_text("Double-click to jump to a match"),
            tooltip::Position::Bottom,
        )
        .into()
    } else {
        let status = if search.failed {
            "Search failed"
        } else if search.query.is_empty() || search.searching() {
            ""
        } else {
            "No matches"
        };
        return interface_text(status).color(colors.secondary).into();
    };
    row![
        current,
        interface_text(format!("/ {total}")).color(colors.secondary)
    ]
    .spacing(6)
    .align_y(Alignment::Center)
    .into()
}

fn terminal_gutter(
    session: usize,
    rows: &[ScreenRow],
    colors: &'static Colors,
) -> Element<'static, Message> {
    let mut numbers = String::new();
    let mut toggles = Column::new().width(18);
    let mut next_button_row = 0;
    for (index, row) in rows.iter().enumerate() {
        if index > 0 {
            numbers.push('\n');
        }
        match row.number {
            Some(RowNumber::Logical(line)) => {
                let _ = write!(numbers, "{line}");
            }
            Some(RowNumber::Continuation) => numbers.push('-'),
            None => continue,
        }
        if let Some((output_line, folded)) = row.fold {
            if index > next_button_row {
                toggles =
                    toggles.push(space().height((index - next_button_row) as f32 * CELL_HEIGHT));
            }
            let (icon, label) = if folded {
                (Icon::Right, "Expand output")
            } else {
                (Icon::Down, "Collapse output")
            };
            toggles = toggles.push(control(
                icon,
                colors.terminal_muted,
                18,
                CELL_HEIGHT as u32,
                Message::ToggleOutput {
                    session,
                    line: output_line,
                },
                label,
                quiet,
            ));
            next_button_row = index + 1;
        }
    }
    row![
        text(numbers)
            .font(TERMINAL_FONT)
            .size(11)
            .line_height(iced::Pixels(CELL_HEIGHT))
            .color(colors.terminal_muted)
            .width(52)
            .align_x(Alignment::End)
            .wrapping(text::Wrapping::None),
        toggles,
    ]
    .spacing(4)
    .into()
}

fn pane_scroll<'a>(
    content: impl Into<Element<'a, Message>>,
) -> scrollable::Scrollable<'a, Message> {
    scrollable(content)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width(5)
                .scroller_width(5)
                .margin(2),
        ))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(scroll_thumb)
}

fn dot(connected: bool, colors: &'static Colors) -> Element<'static, Message> {
    container(space().width(9).height(9))
        .style(move |_| container::Style {
            border: if connected {
                border::rounded(5)
            } else {
                border::rounded(5).width(1.5).color(colors.offline)
            },
            ..surface(if connected {
                colors.online
            } else {
                Color::TRANSPARENT
            })
        })
        .into()
}

fn horizontal_rule(color: Color) -> Element<'static, Message> {
    container(space().height(1))
        .width(Length::Fill)
        .style(move |_| surface(color))
        .into()
}

fn vertical_rule(color: Color, height: impl Into<Length>) -> Element<'static, Message> {
    container(space().width(1).height(height))
        .style(move |_| surface(color))
        .into()
}

fn control(
    icon: Icon,
    color: Color,
    width: u32,
    height: u32,
    action: impl Into<Option<Message>>,
    title: &'static str,
    style: fn(&Theme, button::Status) -> button::Style,
) -> Element<'static, Message> {
    let button = button(container(icon.draw(color)).center_x(width).center_y(height))
        .padding(0)
        .style(style)
        .on_press_maybe(action.into());
    tooltip(
        button,
        text(title).size(12).style(|theme| text::Style {
            color: Some(colors(theme).tooltip_ink),
        }),
        tooltip::Position::Bottom,
    )
    .padding(6)
    .gap(4)
    .delay(Duration::from_millis(500))
    .style(|theme| container::Style {
        border: border::rounded(4),
        ..surface(colors(theme).tooltip)
    })
    .into()
}
