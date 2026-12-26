mod chrome;
mod command_history;
mod connection_rail;
mod editor;
mod files;
mod panes;
mod remote_editor;
mod resize;
mod search_bar;
mod settings;
mod tabs;
mod terminal_completion;
mod terminal_continuation;
mod terminal_scrollbar;
mod terminal_selection;
mod transfers;
mod tree_menu;
mod tunnels;

use std::{fmt::Write, time::Duration};

use iced::time::Instant;
use iced::widget::{
    Column, button, column, container, keyed_column, mouse_area, opaque, row, scrollable, sensor,
    space, stack, text, text_input, tooltip,
};
use iced::{Alignment, Color, Element, Length, Padding, Shadow, Theme, Vector, border};

use crate::i18n::{tr, tr_format};
use crate::icons::Icon;
use crate::model::{
    CommandHistoryAction, ConnectionFilter, HistoryBrowser, Management, SessionStatus,
    SessionTarget, TerminalContinuationAction, TerminalSearch, TerminalZoomAction,
    TerminalZoomPanel, TreeTarget, Workspace,
};
use crate::storage::Connection;
use crate::style::*;
use crate::terminal::caret::Caret;
use crate::terminal::{HistorySource, MONO_ADVANCE, RowNumber, Screen, Size, TerminalMetrics};
use crate::{
    COMMAND_HISTORY_CONNECTION_TREE, CONNECTION_TREE, Message, TERMINAL_SEARCH,
    TERMINAL_SEARCH_POSITION,
};
pub(crate) use files::restore_file_scroll;
use resize::{ResizeEdge, ResizeTarget};
use search_bar::SearchBar;
pub(crate) use terminal_completion::reveal_terminal_completion;
use terminal_scrollbar::VerticalScrollbar;
use terminal_selection::TerminalSurface;
pub(crate) use transfers::scroll_transfers_to_top;

const TREE_ICON_SIZE: u32 = 16;
const SIDEBAR_RAIL_WIDTH: f32 = 40.0;

pub(crate) fn workspace(state: &Workspace) -> Element<'_, Message> {
    let colors = state.appearance.colors();
    let connections = ConnectionTree::new(state, ConnectionTreeView::Sidebar);
    let session = state.active.map(|id| (id, &state.sessions[&id]));
    let mut workspace = column![].width(Length::Fill).height(Length::Fill);
    if !state.preferences.dismissed
        && let Some(warning) = state.preferences.warning()
    {
        let details = interface_text(warning)
            .size(13)
            .wrapping(text::Wrapping::WordOrGlyph)
            .color(colors.validation);
        workspace = workspace.push(
            row![
                container(scrollable(details).style(scroll_thumb))
                    .width(Length::Fill)
                    .max_height(90),
                control(
                    Icon::Close,
                    colors.tool,
                    24,
                    24,
                    Message::DismissPreferenceWarning,
                    tr("Close"),
                    quiet,
                ),
            ]
            .spacing(8)
            .padding([8, 12]),
        );
    }
    if let Some(error) = state
        .storage_error
        .as_deref()
        .or(state.command_history_cleanup_error.as_deref())
        .or(state.appearance_error.as_deref())
        .or(state.tray_unavailable.then_some(tr(
            "The system tray is unavailable. Closing the window again will exit RsTerminal.",
        )))
    {
        workspace = workspace.push(container(text(error).size(13).color(colors.error)).padding(12));
    }
    workspace = workspace.push(panes::grid(state));
    let body = row![connection_sidebar(state, &connections), workspace].height(Length::Fill);
    let mut body = column![
        container(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true)
    ]
    .height(Length::Fill);
    let files_available = state.visible_sessions().next().is_none()
        || state
            .visible_sessions()
            .any(|id| state.sessions[&id].ssh_profile().is_some());
    let show_files = files_available && state.files_expanded;
    if show_files {
        body = body.push(files::panel(state));
    }
    let window_transfers = (state.transfers.visible() && !show_files)
        .then(|| transfers::compact_status(&state.transfers, colors));
    let rail = connection_rail::rail(state, &connections, files_available);
    let body = row![rail, body].height(Length::Fill);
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
                SessionTarget::Local(shell) => (tr("Local"), shell.label().to_owned()),
            };
            (protocol, address, session.is_connected())
        }),
        window_transfers,
        (!state.profiles.is_empty()).then_some(&state.tunnels),
        state.window_state,
        state.appearance,
        state.can_manage_tree() && state.tree_menu.is_none(),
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
        layers = layers.push(tree_menu::tab_menu(menu, state, colors));
    }
    if let Some(draft) = &state.tab_rename {
        layers = layers.push(tabs::rename_dialog(draft, state, colors));
    }
    if let Some(menu) = state.pane_chooser {
        layers = layers.push(panes::chooser(state, menu));
    }
    if let Some(menu) = &state.terminal_menu {
        layers = layers.push(tree_menu::terminal_menu(menu, &state.sftp_settings, colors));
    }
    if let Some(menu) = &state.file_menu {
        layers = layers.push(files::context_menu(
            menu,
            session.map(|(_, session)| session),
            &state.sftp_settings,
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
        layers = layers.push(remote_editor::dialog(
            file,
            connected,
            &state.transfers,
            colors,
        ));
        if let Some(confirmation) = file.confirmation
            && state.close_prompt.is_none()
        {
            layers = layers.push(remote_editor::confirmation(
                confirmation,
                connected && file.can_save(),
                colors,
            ));
        }
    }
    if state.transfers.open {
        layers = layers.push(transfers::center(state, colors));
    }
    if let Some(dialog) = &state.tunnels.dialog {
        layers = layers.push(tunnels::center(state, dialog, colors));
    }
    if let Some(task) = &state.file_form
        && !task.choosing_destination()
    {
        layers = layers.push(editor::file_form_dialog(
            task,
            state.can_submit_file_form(task),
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
    if let Some(dialog) = &state.settings_dialog {
        layers = layers.push(settings::dialog(state, dialog, colors));
        if let Some(task) = dialog.settings_task {
            layers = layers.push(settings::task_overlay(task, colors));
        }
    }
    #[cfg(windows)]
    if let Some(update) = &state.update_dialog {
        layers = layers.push(editor::update_dialog(update, colors));
    }
    if let Some(prompt) = state.trust.front() {
        layers = layers.push(editor::host_verification(prompt, colors));
    }
    if let Some(prompt) = &state.close_prompt {
        layers = layers.push(tabs::close_dialog(prompt, state, colors));
    }
    layers = layers.push(tree_menu::click_position(state.close_prompt.is_some()));
    #[cfg(windows)]
    if state.pending_window_frame().is_some() {
        // A fresh sensor reports the first redraw even if the resize event already arrived.
        layers = layers.push(
            sensor(space().width(Length::Fill).height(Length::Fill))
                .on_resize(Message::WindowFrameLayout),
        );
    }
    layers.into()
}

fn connection_sidebar<'a>(
    state: &'a Workspace,
    connections: &ConnectionTree<'a>,
) -> Element<'a, Message> {
    if !state.sidebar_expanded {
        // Keep the terminal panes in the same widget slot when the tree is hidden.
        return space().into();
    }
    let colors = state.appearance.colors();
    let search = text_input(tr("Search name or IP"), &state.connection_query)
        .font(UI_FONT)
        .size(interface_font_size())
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
        tr("Filter connections"),
        if state.filter_menu_open || state.connection_filter != ConnectionFilter::All {
            selected
        } else {
            accent
        },
    );
    let search_bar = row![search, filter].spacing(8).align_y(Alignment::Center);
    let mut controls = column![search_bar].spacing(6);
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
                option(tr("All"), ConnectionFilter::All),
                option(tr("Connected"), ConnectionFilter::Connected),
                option(tr("Disconnected"), ConnectionFilter::Disconnected),
            ]
            .spacing(4)
            .wrap(),
        );
    }
    // The saved width includes the fixed rail, so existing terminal layouts keep their width.
    let width = state.sidebar_width();
    let panel = container(column![
        container(controls).padding([8, 12]),
        connection_tree(state, connections, ConnectionTreeView::Sidebar)
    ])
    .width(width - SIDEBAR_RAIL_WIDTH)
    .height(Length::Fill)
    .style(move |_| container::Style {
        border: border::rounded(border::top(10)),
        ..surface(colors.sidebar)
    });
    let divider = ResizeEdge {
        target: ResizeTarget::Sidebar(width),
        colors,
    };
    row![panel, Element::new(divider)]
        .height(Length::Fill)
        .into()
}

type ConnectionItem<'a> = (usize, &'a Connection, bool);

#[derive(Clone, Copy)]
enum ConnectionTreeView<'a> {
    Sidebar,
    History(&'a HistoryBrowser),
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
                    && (shell.name().contains(query.as_str())
                        || "local".contains(query.as_str())
                        || "本地".contains(query.as_str())
                        || shell.is_admin() && "管理员".contains(query.as_str())))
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
                tr("local"),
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
            container(interface_text(tr("No matching connections")).color(colors.secondary))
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
                shell.label(),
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
    dialog: &HistoryBrowser,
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
        shell.label(),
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

fn terminal(state: &Workspace, id: usize, width: f32) -> Element<'_, Message> {
    let active = state.active == Some(id);
    let focused = active && state.terminal_focused;
    let ctrl_held = state.keyboard_modifiers.control();
    let session = &state.sessions[&id];
    let show_focus =
        focused && session.is_connected() && state.tab_groups.len() > 1 && !state.group_zoomed;
    let completion = state
        .terminal_completion
        .as_ref()
        .filter(|menu| active && menu.session == id && !menu.dismissed);
    let settings = &state.appearance_settings;
    let appearance = state.appearance;
    let colors = appearance.colors();
    let metrics = state.terminal_metrics;
    let mut layout = Column::new().width(Length::Fill).height(Length::Fill);
    match &session.status {
        SessionStatus::Connecting => {
            let status = if let Some(attempt) = session.reconnect_attempt() {
                tr_format!(
                    "Reconnecting… ({attempt}/{})",
                    "正在重连…（{attempt}/{}）",
                    state.ssh_settings.max_attempts
                )
            } else if session.ssh_profile().is_some() {
                tr("Connecting via SSH…").to_owned()
            } else {
                tr("Starting local terminal…").to_owned()
            };
            layout =
                layout.push(container(text(status).size(13).color(colors.secondary)).padding(8));
        }
        SessionStatus::Offline(_) | SessionStatus::Failed(_) => {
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
            let label = if session.can_reconnect() {
                tr("Reconnect (Enter)")
            } else {
                tr("Restart")
            };
            let reason = session.status.message();
            let status = if let Some(attempt) = session.reconnect_attempt() {
                tr_format!(
                    "{reason} · Waiting to reconnect ({attempt}/{})",
                    "{reason} · 等待自动重连（{attempt}/{}）",
                    state.ssh_settings.max_attempts
                )
            } else {
                reason.to_owned()
            };
            let mut actions = row![
                text(status).size(13).color(color).width(Length::Fill),
                action(label, Message::RetrySession(id)),
            ];
            if let Some(profile) = session.ssh_profile() {
                actions = actions.push(action(
                    tr("Edit connection"),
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
                text(tr("Enabling bracketed paste…"))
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
                    text(tr(error))
                        .size(12)
                        .color(colors.error)
                        .width(Length::Fill),
                    action(tr("Enable temporarily"), false),
                    action(tr("Enable permanently"), true),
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
            container(text(tr(error)).size(12).color(colors.error))
                .padding(8)
                .into()
        })
    };
    let queued = session.remaining_paste_lines();
    let has_feedback = notice.is_some() || queued > 0;
    let mut feedback = column(notice).width(Length::Fill);
    if queued > 0 {
        let cancel = button(interface_text(tr("Cancel remaining")))
            .padding([4, 8])
            .style(quiet)
            .on_press(Message::CancelTerminalPaste(id));
        feedback = feedback.push(
            container(
                row![
                    text(tr_format!(
                        "Waiting for the shell prompt · {queued} queued",
                        "正在等待命令提示符 · 还有 {queued} 行待粘贴"
                    ))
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
                    .map(|result| (result, search.input.current))
            });
            screen.screen(
                appearance,
                settings,
                matches,
                session.continuation.as_ref().map(|draft| &draft.origin),
                completion.and_then(|menu| menu.suggestions.first()),
            )
        },
    );
    let search = search.filter(|_| screen.searchable);
    let scrolled = screen.is_scrolled();
    let feedback_at_bottom = search.is_some()
        || (!scrolled
            && screen
                .continuation_position
                .or(screen.cursor)
                .is_some_and(|(row, _)| row < 2));
    let gutter = terminal_gutter(
        Some(id),
        screen.rows.iter().map(|row| (row.number, row.fold)),
        screen.gutter_digits,
        metrics,
        settings,
        colors,
    );
    let background = screen.background;
    let caret = Caret {
        style: screen.cursor_style,
        blink: screen.cursor_blink,
        color: screen.cursor_color,
    };
    let content = Element::new(TerminalSurface {
        session: id,
        metrics,
        tab: session.terminal_id(),
        revision: screen.selection_revision,
        rows: screen.rows,
        columns: screen.columns,
        modifiers: state.keyboard_modifiers,
        links_only: session.continuation.is_some(),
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
            .map(|(line, column)| (line, column, caret)),
    });
    let content = if let (Some(draft), Some(tab)) = (&session.continuation, session.terminal_id()) {
        Element::new(terminal_continuation::TerminalContinuation {
            grid: content,
            metrics,
            ctrl_held,
            editor: terminal_continuation::editor(
                (id, tab),
                &draft.content,
                active,
                metrics,
                screen.foreground,
                background,
                colors.selected,
                caret,
            ),
            position: screen.continuation_position,
            prompt_column: draft.origin.prompt_column(),
            reveal_editor: focused.then_some(Message::SeekTerminalScroll {
                session: id,
                tab: Some(tab),
                fraction: 1.0,
            }),
            command_rows: draft.origin.command_rows,
            background,
        })
    } else {
        content
    };
    let mut grid_layers = stack![content];
    if let (Some(menu), Some(position)) = (completion, screen.completion_position) {
        grid_layers = grid_layers.push(terminal_completion::anchor(
            menu,
            position,
            metrics,
            state.command_settings.visible_suggestion_rows,
            ctrl_held,
            colors,
        ));
    }
    let grid = container(grid_layers)
        .width(Length::Fill)
        .height(Length::Fill)
        .clip(true)
        .style(move |_| surface(background));
    let resized = move |size| Message::ResizeTerminal(id, Size::from_pixels(size, metrics));
    // A zoom changes the PTY grid even when the pane's pixel bounds stay the same.
    let grid = sensor(grid)
        .key((id, session.terminal_id(), metrics))
        .on_show(resized)
        .on_resize(resized);
    let tab = session.terminal_id();
    let position = screen.scroll_position;
    let scrollbar = Element::new(VerticalScrollbar {
        owner: Some((id, tab)),
        position: move || position,
        seek: move |fraction| {
            Some(Message::SeekTerminalScroll {
                session: id,
                tab,
                fraction,
            })
        },
        focus: Message::FocusTerminal(id),
        colors,
    });
    let grid = row![]
        .extend(gutter)
        .push(grid)
        .spacing(6)
        .width(Length::Fill);
    let terminal = mouse_area(
        container(row![grid, scrollbar].height(Length::Fill))
            .padding(Padding::from(8u16).right(2.0))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| {
                let mut style = surface(background);
                if show_focus {
                    style.border = border::rounded(0).width(1).color(colors.focus);
                }
                style
            }),
    )
    .on_press(Message::FocusTerminal(id))
    .on_scroll(move |delta| Message::TerminalWheel(id, delta));
    // Overlay controls and feedback must not resize the PTY or move a draft.
    let mut layers = stack![terminal];
    let inset = Padding::from(8.0).right(20);
    let zoom = state
        .terminal_zoom_panel
        .filter(|panel| panel.session == id);
    let mut panels = Column::new()
        .width(Length::Fill)
        .padding(inset)
        .align_x(Alignment::End);
    if let Some(search) = search {
        let search_width = width - inset.x();
        let panel = if active {
            terminal_search_bar(
                id,
                search,
                session.search_case_sensitive,
                search_width,
                colors,
            )
        } else {
            let title = tr_format!(
                "Find: {}  ·  {}",
                "查找 {}  ·  {}",
                search.input.query,
                search.match_count()
            );
            let bar = container(clipped_text(interface_text(title).color(colors.secondary)))
                .padding([0, 8])
                .center_y(32);
            container(mouse_area(bar).on_press(Message::ResumeTerminalSearch(id)))
                .width(search_width.clamp(0.0, 320.0))
                .center_y(32)
                .clip(true)
                .style(move |_| floating_panel(colors.title_bar, colors.rule, 8.0))
                .into()
        };
        let mut panel = mouse_area(opaque(panel));
        if ctrl_held {
            panel = panel.on_scroll(move |delta| Message::TerminalWheel(id, delta));
        }
        panels = panels.push(panel).spacing(8);
    } else if zoom.is_some() {
        // Keep the zoom controls' hover state when the search bar opens or closes.
        panels = panels.push(space());
    }
    if let Some(panel) = zoom {
        panels = panels.push(terminal_zoom_controls(metrics, panel, colors));
    }
    if scrolled {
        let jump = control(
            Icon::LastMatch,
            if screen.new_output {
                colors.accent
            } else {
                colors.tool
            },
            28,
            28,
            Message::SeekTerminalScroll {
                session: id,
                tab,
                fraction: 1.0,
            },
            if screen.new_output {
                tr("New output · Scroll to bottom")
            } else {
                tr("Scroll to bottom")
            },
            if screen.new_output {
                accent
            } else {
                scroll_button
            },
        );
        layers = layers.push(
            container(jump)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(inset.bottom(12))
                .align_x(Alignment::End)
                .align_y(Alignment::End),
        );
    }
    if has_feedback {
        let feedback = opaque(container(feedback).style(move |_| surface(colors.window)));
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
    // Keep the controls above the jump button in short splits and give them a
    // stable position in the widget tree as the user scrolls through history.
    let mut terminal = stack![layers];
    if search.is_some() || zoom.is_some() {
        terminal = terminal.push(panels);
    }
    layout.push(terminal).into()
}

fn terminal_zoom_controls(
    metrics: TerminalMetrics,
    panel: TerminalZoomPanel,
    colors: &'static Colors,
) -> Element<'static, Message> {
    let id = panel.session;
    let zoom = move |action| Message::TerminalZoom(id, action);
    let adjust = |icon: Icon, step: i8| {
        let enabled = (f32::from(MIN_FONT_SIZE)..=f32::from(MAX_FONT_SIZE))
            .contains(&(metrics.font_size + f32::from(step)));
        let color = if enabled {
            colors.ink
        } else {
            colors.ink.scale_alpha(0.35)
        };
        button(container(icon.draw(color)).center(32))
            .padding(0)
            .style(quiet)
            .on_press_maybe(enabled.then_some(zoom(TerminalZoomAction::Adjust(step))))
    };
    let reset = button(
        container(interface_text(tr("RESET")).shaping(text::Shaping::Advanced))
            .center_x(62)
            .center_y(32),
    )
    .padding(0)
    .style(move |theme, status| button::Style {
        text_color: colors.accent,
        border: border::rounded(16).width(1).color(colors.focus),
        ..quiet(theme, status)
    })
    .on_press(zoom(TerminalZoomAction::Reset));
    let percent = interface_text(format!("{}%", metrics.scaled(100.0)))
        .width(Length::Fill)
        .color(colors.ink);
    let controls = row![
        percent,
        adjust(Icon::Minimize, -1),
        adjust(Icon::Plus, 1),
        reset,
    ]
    .align_y(Alignment::Center)
    .spacing(3);
    let controls = container(controls)
        .width(236)
        .padding([6, 12])
        .style(move |_| floating_panel(colors.panel, colors.rule, 12.0));
    let controls = mouse_area(opaque(controls))
        .on_enter(zoom(TerminalZoomAction::Hover(true)))
        .on_exit(zoom(TerminalZoomAction::Hover(false)))
        .on_scroll(move |delta| Message::TerminalWheel(id, delta));
    let deadline = panel.deadline;
    sensor(controls)
        .key(deadline)
        .delay(deadline.saturating_duration_since(Instant::now()))
        .on_show(move |_| zoom(TerminalZoomAction::Hide(deadline)))
        .into()
}

fn floating_panel(background: Color, outline: Color, radius: f32) -> container::Style {
    container::Style {
        border: border::rounded(radius).width(1).color(outline),
        shadow: Shadow {
            color: Color::BLACK.scale_alpha(0.18),
            offset: Vector::new(0.0, 3.0),
            blur_radius: 10.0,
        },
        ..surface(background)
    }
}

fn scroll_button(theme: &Theme, status: button::Status) -> button::Style {
    let colors = colors(theme);
    let mut style = quiet(theme, status);
    style
        .background
        .get_or_insert(colors.panel.scale_alpha(0.82).into());
    style.border = border::rounded(7).width(1).color(colors.rule);
    style
}

fn terminal_search_bar<'a>(
    id: usize,
    search: &'a TerminalSearch,
    case_sensitive: bool,
    width: f32,
    colors: &'static Colors,
) -> Element<'a, Message> {
    SearchBar {
        input: &search.input,
        placeholder: tr("Find in terminal"),
        query_id: TERMINAL_SEARCH,
        position_id: TERMINAL_SEARCH_POSITION,
        matches: search.match_count(),
        case_sensitive,
        searching: search.searching(),
        failed: search.failed,
    }
    .floating(width, colors, move |action| {
        Message::TerminalSearch(id, action)
    })
}

fn terminal_gutter<'a>(
    session: Option<usize>,
    rows: impl Iterator<Item = (Option<RowNumber>, Option<(i64, bool)>)>,
    digits: u32,
    metrics: TerminalMetrics,
    settings: &AppearanceSettings,
    colors: &'static Colors,
) -> Option<Element<'a, Message>> {
    if !settings.show_line_numbers && !settings.show_fold_buttons {
        return None;
    }
    let number_size = metrics.scaled(LINE_NUMBER_FONT_SIZE);
    let mut numbers = String::new();
    let mut toggles = Column::new().width(18);
    let mut next_button_row = 0;
    for (index, (number, fold)) in rows.enumerate() {
        if settings.show_line_numbers {
            if index > 0 {
                numbers.push('\n');
            }
            match number {
                Some(RowNumber::Logical(line)) => {
                    let _ = write!(numbers, "{line}");
                }
                Some(RowNumber::Continuation) => numbers.push(WRAPPED_LINE_MARK),
                None => {}
            }
        }
        if settings.show_fold_buttons
            && let Some((output_line, folded)) = fold
        {
            if index > next_button_row {
                let gap = (index - next_button_row) as f32 * metrics.cell_height;
                toggles = toggles.push(space().height(gap));
            }
            let (icon, label) = if folded {
                (Icon::Right, tr("Expand output"))
            } else {
                (Icon::Down, tr("Collapse output"))
            };
            let toggle = if let Some(session) = session {
                control(
                    icon,
                    colors.terminal_muted,
                    18,
                    metrics.cell_height as u32,
                    Message::ToggleOutput {
                        session,
                        line: output_line,
                    },
                    label,
                    quiet,
                )
            } else {
                container(icon.draw(colors.terminal_muted))
                    .center_x(18)
                    .center_y(metrics.cell_height)
                    .into()
            };
            toggles = toggles.push(toggle);
            next_button_row = index + 1;
        }
    }
    let mut gutter = row![].spacing(4);
    if settings.show_line_numbers {
        gutter = gutter.push(
            text(numbers)
                .font(TERMINAL_FONT)
                .size(number_size)
                .line_height(iced::Pixels(metrics.cell_height))
                .color(colors.terminal_muted)
                .width(digits as f32 * number_size * MONO_ADVANCE + 2.0)
                .align_x(Alignment::End)
                .wrapping(text::Wrapping::None),
        );
    }
    if settings.show_fold_buttons {
        gutter = gutter.push(toggles);
    }
    Some(gutter.into())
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
